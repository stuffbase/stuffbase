//! A selection is compiled independently of the rows on the current page.
//! Aliases are JSON keys only. SQL comes from resolved schema fields, never
//! from the wire spelling of an alias, field, class or sort direction.
use super::*;

pub(super) const MAX_NODES: usize = 128;
pub(super) const MAX_ROWS: usize = 4096;
pub(super) const MAX_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_ALIAS: usize = 128;

pub struct Selection(BTreeMap<String, Entry>);

impl Selection {
    pub(super) fn axes(keys: &[String]) -> Self {
        Self(
            keys.iter()
                .map(String::as_str)
                .chain([SIZE_KEY])
                .map(|k| (k.to_owned(), Entry::Scalar(k.to_owned())))
                .collect(),
        )
    }

    fn valid_alias(key: &str) -> bool {
        !key.trim().is_empty() && key.len() <= MAX_ALIAS && !key.chars().any(char::is_control)
    }

    // Browser members are ordered by their JavaScript keys. Disallow aliases
    // that would reorder columns or cannot round-trip safely as plain objects.
    pub(crate) fn valid_saved_alias(key: &str) -> bool {
        Self::valid_alias(key)
            && !matches!(
                key,
                "__proto__" | "prototype" | "constructor" | "$serde_json::private::RawValue"
            )
            && !(key.bytes().all(|b| b.is_ascii_digit()) && (!key.starts_with('0') || key == "0"))
    }

    pub(super) fn check_browser(&self) -> Result<()> {
        for (key, entry) in &self.0 {
            ensure!(Self::valid_saved_alias(key), "invalid saved alias");
            if let Entry::Edge(Named(edge)) = entry {
                ensure!(
                    edge.offset.unwrap_or(0) as u64 <= 9_007_199_254_740_991,
                    "invalid saved offset"
                );
                edge.select.check_browser()?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Scalar(String),
    Edge(Named<Relation>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Relation {
    field: String,
    #[serde(default, deserialize_with = "argument")]
    class: Option<String>,
    #[serde(default, deserialize_with = "optional_clauses")]
    filters: Option<Vec<Filter>>,
    #[serde(default, deserialize_with = "optional_clauses")]
    sort: Option<Vec<Sort>>,
    #[serde(default, deserialize_with = "bound")]
    limit: Option<usize>,
    #[serde(default, deserialize_with = "bound")]
    offset: Option<usize>,
    select: Selection,
}

// Even an explicit [] is not an argument of a group key.
fn optional_clauses<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Vec<T>>, D::Error> {
    clauses(d).map(Some)
}

fn bound<'de, D: Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    usize::deserialize(d).map(Some)
}

impl<'de> Deserialize<'de> for Selection {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> de::Visitor<'de> for Object {
            type Value = Selection;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a selection object")
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Selection, A::Error> {
                let mut entries = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !Selection::valid_alias(&key) {
                        return Err(de::Error::custom("invalid select alias"));
                    }
                    if entries.contains_key(&key) {
                        return Err(de::Error::custom("duplicate select alias"));
                    }
                    if entries.len() >= MAX_NODES {
                        return Err(de::Error::custom("too many select fields"));
                    }
                    entries.insert(key, map.next_value()?);
                }
                Ok(Selection(entries))
            }
        }
        d.deserialize_map(Object)
    }
}

pub(super) fn decode<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Selection>, D::Error> {
    Selection::deserialize(d).map(Some)
}

struct Plan<'a> {
    columns: Vec<(&'a str, Field)>,
    edges: Vec<Edge<'a>>,
}

struct Edge<'a> {
    alias: &'a str,
    many: bool,
    sql: String,
    args: Vec<Sql>,
    offset: usize,
    child: Plan<'a>,
}

fn compatible(schema: &Schema, class: &str, target: &str) -> bool {
    schema
        .get(class)
        .is_some_and(|def| reverse::is_a(schema, def, target))
}

fn compile<'a>(
    adapter: &dyn Adapter,
    tx: &Connection,
    class: &str,
    selection: &'a Selection,
    depth: usize,
    nodes: &mut usize,
) -> Result<Plan<'a>> {
    ensure!(depth <= MAX_DEPTH, "select too deep");
    *nodes += selection.0.len();
    ensure!(*nodes <= MAX_NODES, "too many select fields");
    let (_, direct) = library::root(adapter, class)?;
    let mut plan = Plan {
        columns: vec![],
        edges: vec![],
    };
    for (alias, entry) in &selection.0 {
        match entry {
            Entry::Scalar(key) => {
                let f = paths::resolve(adapter, &direct, key)?;
                ensure!(depth + f.via.len() <= MAX_DEPTH, "select too deep");
                ensure!(
                    !f.many
                        && matches!(
                            f.kind,
                            "UInt" | "Bool" | "Blob" | "Link" | "Text" | "Token" | "DateTime"
                        ),
                    "expected a scalar select field"
                );
                plan.columns.push((alias, f));
            }
            Entry::Edge(Named(r)) => {
                let f = paths::resolve(adapter, &direct, &r.field)?;
                let target = f.target.context("expected a Link")?;
                ensure!(
                    f.via.is_empty() && f.expression.is_none() && f.scopes.len() <= 1,
                    "select a direct relation at each level"
                );
                ensure!(
                    !f.many || !f.nullable,
                    "nullable Link members are not supported"
                );
                if f.scopes.first().is_some_and(paths::Collection::optional) {
                    // A null container is not an empty page. Its guarded count
                    // is a presence marker, overwritten only for present pages.
                    let key = format!("{}.count", f.collection.as_ref().unwrap());
                    plan.columns
                        .push((alias, paths::resolve(adapter, &direct, &key)?));
                }
                let class = r.class.as_deref().unwrap_or(target);
                ensure!(
                    compatible(adapter.schema(), class, target),
                    "invalid relation class"
                );
                let (sql, args) = relation_sql(adapter, tx, class, &f, r)?;
                plan.edges.push(Edge {
                    alias,
                    many: f.many,
                    sql,
                    args,
                    offset: r.offset.unwrap_or(0),
                    child: compile(adapter, tx, class, &r.select, depth + 1, nodes)?,
                });
            }
        }
    }
    Ok(plan)
}

fn relation_sql(
    adapter: &dyn Adapter,
    tx: &Connection,
    class: &str,
    f: &Field,
    r: &Relation,
) -> Result<(String, Vec<Sql>)> {
    let sort = r.sort.as_deref().unwrap_or_default();
    ensure!(
        f.many || (sort.is_empty() && r.limit.is_none() && r.offset.is_none()),
        "cannot page or sort a single Link"
    );
    let limit = r.limit.unwrap_or_else(default_limit);
    let offset = r.offset.unwrap_or(0);
    ensure!(
        (1..=100).contains(&limit) && offset <= i64::MAX as usize,
        "invalid relation page"
    );
    ensure!(sort.len() <= MAX_SORT, "too many sort fields");
    let q = Query(Named(QueryFields {
        class: class.to_owned(),
        search: None,
        ids: None,
        cards: None,
        select: None,
        filters: r.filters.clone().unwrap_or_default(),
        group: None,
        groups: None,
        choices: None,
        sort: sort
            .iter()
            .map(|s| Sort {
                field: s.field.clone(),
                dir: s.dir.clone(),
            })
            .collect(),
        limit,
        offset,
    }));
    let (table, direct) = library::root(adapter, class)?;
    let (fields, _) = paths::requested(adapter, direct, &q)?;
    let mut sorted = BTreeSet::new();
    for s in &q.sort {
        ensure!(
            matches!(s.dir.as_str(), "asc" | "desc")
                && sorted.insert(&s.field)
                && fields.iter().any(|x| x.key == s.field && x.sortable),
            "invalid relation sort"
        );
    }
    let mut args = vec![];
    let relation = f
        .reverse
        .as_ref()
        .map_or(&f.table, |reverse| &reverse.batch_relation);
    let mut source = format!("FROM {relation} rel JOIN {table} c ON c.id=rel.{} WHERE rel.{} IN (SELECT value FROM json_each(?))", f.column, f.owner());
    if !q.filters.is_empty() {
        source.push_str(" AND ");
        source.push_str(&predicate::compile(&q.filters, &fields, &table, &mut args)?);
        suffix::register(tx, &q)?;
    }
    if !f.many {
        return Ok((format!("SELECT rel.id,c.id,1,1 {source}"), args));
    }
    // Flat adapters omit position on sets. Ordinary lists, including
    // sparsely positioned lists, must retain storage order and multiplicity.
    let positioned = f.reverse.is_none()
        && (!adapter.flat_collections()
            || tx
                .prepare(&format!("SELECT * FROM {} LIMIT 0", f.table))?
                .column_names()
                .contains(&"position"));
    let order = if positioned && q.sort.is_empty() {
        "rel.position".to_owned()
    } else if positioned {
        format!("{},rel.position", ordering::record_order(tx, &fields, &q)?)
    } else {
        ordering::record_order(tx, &fields, &q)?
    };
    // Retain the first row as a total sentinel even beyond the last page.
    // Subtracting the offset avoids overflowing i64 at the upper bound.
    let sql = format!(
        "SELECT owner,child,total,n FROM (
        SELECT rel.owner_id owner,c.id child,count(*) OVER (PARTITION BY rel.owner_id) total,
        row_number() OVER (PARTITION BY rel.owner_id ORDER BY {order}) n {source}
        ) WHERE n=1 OR (n>? AND n-?<=?) ORDER BY owner,n"
    );
    args.extend([
        Sql::Integer(offset as i64),
        Sql::Integer(offset as i64),
        Sql::Integer(limit as i64),
    ]);
    Ok((sql, args))
}

struct Budget {
    rows: usize,
    bytes: usize,
}

impl Budget {
    fn charge(&mut self, n: usize) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_sub(n)
            .context("select byte limit exceeded")?;
        Ok(())
    }
}

// Measure the escaped JSON, including all nested envelopes, without building
// another copy. The preliminary checks below also bound work before encoding.
struct ByteLimit(usize);
impl std::io::Write for ByteLimit {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| std::io::Error::other("select byte limit exceeded"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn scalar(
    adapter: &dyn Adapter,
    f: &Field,
    value: rusqlite::types::ValueRef<'_>,
    budget: &mut Budget,
) -> Result<Value> {
    use rusqlite::types::ValueRef::*;
    match value {
        Null => return Ok(Value::Null),
        Text(s) | Blob(s) => budget.charge(s.len())?,
        _ => (),
    }
    // Convert fallibly: ValueRef -> Sql assumes valid UTF-8, while an
    // application-provided SQL expression may have produced arbitrary TEXT.
    let stored = match value {
        Text(s) => Sql::Text(std::str::from_utf8(s)?.to_owned()),
        other => other.into(),
    };
    if !f.count && f.expression.is_none() {
        let shape = match (f.target, f.named) {
            (Some(t), _) => Shape::Link(t),
            (_, Some(n)) => Shape::Named(n, f.kind),
            _ => Shape::Atom(f.kind),
        };
        if let Some(decoded) = adapter.decode(shape, &stored) {
            return decoded;
        }
    }
    Ok(match (f.kind, stored) {
        ("Link", Sql::Integer(n)) if n > 0 => Value::String(n.to_string()),
        ("UInt", Sql::Integer(n)) if n >= 0 => Value::from(n),
        ("Bool", Sql::Integer(n @ 0..=1)) => Value::Bool(n == 1),
        ("Blob", Sql::Blob(s)) => Value::String(hex::encode(s)),
        ("Token" | "Text" | "DateTime", Sql::Text(s)) => Value::String(s),
        _ => bail!("invalid stored select value"),
    })
}

impl Plan<'_> {
    fn load(
        &self,
        adapter: &dyn Adapter,
        tx: &Connection,
        ids: &[i64],
        budget: &mut Budget,
    ) -> Result<Vec<Value>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        budget.rows = budget
            .rows
            .checked_sub(ids.len())
            .context("select row limit exceeded")?;
        // Reserve the minimum encoded structure before building repeated
        // objects. Escapes, delimiters and actual values are checked at exit.
        budget.charge(ids.len() * r#"{"id":0,"type":"","data":{}}"#.len())?;
        let keys = serde_json::to_string(ids)?;
        let mut sql = String::from("SELECT shelf.key,c.kind");
        for (_, f) in &self.columns {
            sql.push(',');
            sql.push_str(&f.scalar_sql());
        }
        sql.push_str(" FROM json_each(?) shelf CROSS JOIN entities c ON c.id=shelf.value");
        // Use the array index, not the ID: the same child can occur repeatedly
        // and each occurrence gets its own independently budgeted subtree.
        let mut records = vec![Value::Null; ids.len()];
        {
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query([&keys])?;
            while let Some(row) = rows.next()? {
                let i = usize::try_from(row.get::<_, i64>(0)?)?;
                let mut record = json!({"id":ids[i], "type":row.get::<_,String>(1)?, "data":{}});
                for (j, (alias, f)) in self.columns.iter().enumerate() {
                    budget.charge(alias.len() + 3)?;
                    record["data"][*alias] = scalar(adapter, f, row.get_ref(j + 2)?, budget)?;
                }
                records[i] = record;
            }
        }
        ensure!(!records.iter().any(Value::is_null), "missing select record");
        for edge in &self.edges {
            edge.attach(adapter, tx, ids, &keys, &mut records, budget)?;
        }
        Ok(records)
    }
}

#[derive(Default)]
struct Page {
    total: usize,
    ids: Vec<i64>,
}

impl Edge<'_> {
    fn pages(&self, tx: &Connection, keys: &str, remaining: usize) -> Result<BTreeMap<i64, Page>> {
        let mut stmt = tx.prepare(&self.sql)?;
        let keys = Sql::Text(keys.to_owned());
        let mut rows = stmt.query(params_from_iter(std::iter::once(&keys).chain(&self.args)))?;
        let mut pages = BTreeMap::<i64, Page>::new();
        let mut seen = 0;
        while let Some(row) = rows.next()? {
            let page = pages.entry(row.get(0)?).or_default();
            page.total = usize::try_from(row.get::<_, i64>(2)?)?;
            if row.get::<_, i64>(3)? > self.offset as i64 {
                seen += 1;
                ensure!(seen <= remaining, "select row limit exceeded");
                page.ids.push(row.get(1)?);
            }
        }
        Ok(pages)
    }

    fn attach(
        &self,
        adapter: &dyn Adapter,
        tx: &Connection,
        ids: &[i64],
        keys: &str,
        records: &mut [Value],
        budget: &mut Budget,
    ) -> Result<()> {
        let pages = self.pages(tx, keys, budget.rows)?;
        let empty = Page::default();
        let page = |id: &i64| pages.get(id).unwrap_or(&empty);
        let mut children = vec![];
        for (id, record) in ids.iter().zip(records.iter()) {
            let marker = record["data"].get(self.alias);
            if marker.is_none() {
                budget.charge(self.alias.len() + 3)?;
            }
            if marker.is_some_and(Value::is_null) {
                ensure!(page(id).total == 0, "absent collection contains members");
            } else if self.many {
                budget.charge(r#"{"items":[],"total":0,"more":true}"#.len())?;
            }
            children.extend_from_slice(&page(id).ids);
            ensure!(children.len() <= budget.rows, "select row limit exceeded");
        }
        let mut values = self.child.load(adapter, tx, &children, budget)?.into_iter();
        for (id, record) in ids.iter().zip(records) {
            let page = page(id);
            let data = &mut record["data"];
            if data.get(self.alias).is_some_and(Value::is_null) {
                continue;
            }
            let mut items = values.by_ref().take(page.ids.len());
            data[self.alias] = if self.many {
                let mut result = json!({"total":page.total,"more":page.total.saturating_sub(self.offset)>page.ids.len()});
                result["items"] = Value::Array(items.collect());
                result
            } else {
                items.next().unwrap_or(Value::Null)
            };
        }
        Ok(())
    }
}

pub(super) fn project(
    adapter: &dyn Adapter,
    tx: &Connection,
    class: &str,
    selection: &Selection,
    ids: &[i64],
) -> Result<Vec<Value>> {
    let plan = compile(adapter, tx, class, selection, 0, &mut 0)?;
    let mut budget = Budget {
        rows: MAX_ROWS,
        bytes: MAX_BYTES,
    };
    let result = plan.load(adapter, tx, ids, &mut budget)?;
    serde_json::to_writer(ByteLimit(MAX_BYTES), &result)?;
    Ok(result)
}

// The replay predicate carries the exact key; the label may be translated or
// replaced by a Link's display name. An empty scope instead tests its count.
fn group_key<'a>(field: &Field, part: &'a Value) -> Result<Option<&'a str>> {
    let filter = &part["filter"];
    if filter["field"] != field.key || filter["op"] == "missing" {
        return Ok(None);
    }
    filter["value"]
        .as_str()
        .map(Some)
        .context("missing group value")
}

fn group_value(field: &Field, part: &Value) -> Result<Value> {
    let Some(lower) = group_key(field, part)? else {
        return Ok(Value::Null);
    };
    let upper = part["filter"]["end"].as_str().unwrap_or(lower);
    Ok(match field.kind {
        "Link" | "Token" => Value::from(lower),
        "Bool" => Value::Bool(lower.parse()?),
        "DateTime" => json!({"lower":lower,"upper":upper}),
        "UInt" => json!({"lower":lower.parse::<u64>()?,"upper":upper.parse::<u64>()?}),
        _ => bail!("invalid group field"),
    })
}

pub(super) fn project_groups(
    adapter: &dyn Adapter,
    tx: &Connection,
    fields: &[Field],
    by: &[String],
    selection: &Selection,
    groups: &mut [Value],
) -> Result<()> {
    let mut nodes = selection.0.len();
    let mut budget = Budget {
        rows: MAX_ROWS
            .checked_sub(groups.len())
            .context("select row limit exceeded")?,
        bytes: MAX_BYTES,
    };
    let mut data = vec![json!({}); groups.len()];
    let mut expansions = vec![];
    for (alias, entry) in &selection.0 {
        budget.charge((alias.len() + 3) * groups.len())?;
        let key = match entry {
            Entry::Scalar(key) if key == SIZE_KEY => {
                for (row, group) in data.iter_mut().zip(groups.iter()) {
                    row[alias] = group["count"].clone();
                }
                continue;
            }
            Entry::Scalar(key) => key,
            Entry::Edge(Named(r)) => &r.field,
        };
        let axis = by
            .iter()
            .position(|k| k == key)
            .context("select a group key")?;
        let field = fields
            .iter()
            .find(|f| &f.key == key)
            .context("unknown group key")?;
        if let Entry::Edge(Named(r)) = entry {
            ensure!(
                r.filters.is_none() && r.sort.is_none() && r.limit.is_none() && r.offset.is_none(),
                "cannot filter, sort or page a group key"
            );
            let target = field.target.context("expected a Link group key")?;
            let class = r.class.as_deref().unwrap_or(target);
            ensure!(
                compatible(adapter.schema(), class, target),
                "invalid relation class"
            );
            let child = compile(adapter, tx, class, &r.select, 1, &mut nodes)?;
            let mut keys = Vec::with_capacity(groups.len());
            for (row, group) in data.iter_mut().zip(groups.iter()) {
                let key = group_key(field, &group["parts"][axis])?;
                keys.push(key.map(str::parse::<i64>).transpose()?);
                row[alias] = Value::Null;
            }
            if keys.iter().any(Option::is_some) {
                expansions.push((alias, class, child, keys));
            }
        } else {
            let mut remaining = ByteLimit(budget.bytes);
            for (row, group) in data.iter_mut().zip(groups.iter()) {
                let value = group_value(field, &group["parts"][axis])?;
                serde_json::to_writer(&mut remaining, &value)?;
                row[alias] = value;
            }
            budget.bytes = remaining.0;
        }
    }
    // Narrow in bulk *before* loading the subtree. Keep original ordinals so
    // repeated IDs consume budget separately and unmatched slots stay null.
    for (alias, class, child, keys) in expansions {
        let (table, _) = library::root(adapter, class)?;
        let mut stmt = tx.prepare(&format!(
            "SELECT shelf.key,c.id FROM json_each(?) shelf CROSS JOIN {table} c ON c.id=shelf.value"
        ))?;
        let mut rows = stmt.query([serde_json::to_string(&keys)?])?;
        let mut slots = vec![];
        let mut ids = vec![];
        while let Some(row) = rows.next()? {
            slots.push(usize::try_from(row.get::<_, i64>(0)?)?);
            ids.push(row.get(1)?);
        }
        let values = child.load(adapter, tx, &ids, &mut budget)?;
        for (slot, value) in slots.into_iter().zip(values) {
            data[slot][alias] = value;
        }
    }
    serde_json::to_writer(ByteLimit(MAX_BYTES), &data)?;
    for (group, row) in groups.iter_mut().zip(data) {
        group["data"] = row;
    }
    Ok(())
}
