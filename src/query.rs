//! Read-only exploration. Only a checked schema and trusted application hooks
//! supply SQL identifiers. Client requests select declared paths and bind values.
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params_from_iter, types::Value as Sql, Connection};
use serde::{de, Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use stuffbase_schema::{Definition, Kind, Schema, Shape};
mod choices;
mod cluster;
mod compound;
mod library;
mod ordering;
mod paths;
mod predicate;
mod projection;
mod reverse;
mod suffix;
#[cfg(test)]
mod tests;

const MAX_FILTERS: usize = 32;
const MAX_DEPTH: usize = 4;
// Link hops and nested collection scopes are different dimensions. Leave
// headroom for each member block's map/array in the bounded JSON parser.
const MAX_MEMBER_DEPTH: usize = 24;
const MAX_GROUPS: usize = 6;
const MAX_SORT: usize = MAX_GROUPS + 1;
const SIZE_KEY: &str = "$count";
const MAX_VALUE: usize = 65536;

/// Application-specific projections run on the same snapshot as selection.
/// SQL hooks must return trusted expressions, never interpolate user input.
pub trait Adapter: crate::storage::Adapter {
    fn schema(&self) -> &Schema;
    fn load(&self, db: &Connection, id: i64, links: &mut BTreeSet<i64>) -> Result<Value>;
    fn extra_fields(&self, _def: &Definition, _out: &mut Vec<Field>) {}
    /// Nullable display expression for `entities e`, and additional joins.
    fn label_sql(&self) -> (String, String) {
        ("NULL".into(), String::new())
    }
    fn cards(&self, db: &Connection, ids: &BTreeSet<i64>) -> Result<BTreeMap<String, Value>> {
        ids.iter()
            .map(|&id| Ok((id.to_string(), self.load(db, id, &mut BTreeSet::new())?)))
            .collect()
    }
    /// The search string is bound at the supplied 1-based parameter index.
    fn search_sql(&self, _class: &str, fields: &[Field], parameter: usize) -> String {
        let tests = fields
            .iter()
            .filter(|f| {
                f.via.is_empty()
                    && f.expression.is_none()
                    && matches!(f.kind, "Text" | "Token" | "DateTime")
            })
            .map(|f| {
                format!(
                    "c.id IN (SELECT {} FROM {} WHERE instr(lower({}),?{parameter})>0)",
                    f.owner(),
                    f.table,
                    f.column
                )
            })
            .collect::<Vec<_>>();
        if tests.is_empty() {
            format!("?{parameter} IS NULL")
        } else {
            format!("({})", tests.join(" OR "))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sort {
    field: String,
    dir: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choices {
    field: String,
    #[serde(default)]
    search: String,
    #[serde(default, deserialize_with = "clauses")]
    within: Vec<Filter>,
}

// Serde normally accepts positional arrays as structs. Query objects use
// named keys only, including inside filters, sort and candidate requests.
struct Named<T>(T);
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Named<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Object<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Object<T> {
            type Value = Named<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a query object")
            }
            fn visit_map<A: de::MapAccess<'de>>(self, m: A) -> Result<Self::Value, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(m)).map(Named)
            }
        }
        d.deserialize_map(Object(std::marker::PhantomData))
    }
}

fn clauses<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Vec::<Named<T>>::deserialize(d)?
        .into_iter()
        .map(|entry| entry.0)
        .collect())
}

#[derive(Deserialize)]
#[serde(transparent)]
pub struct Query(Named<QueryFields>);

/// A field selection shared by `get_selected` and record queries. Names and
/// paths are validated against the actual schema when the selection runs.
pub use projection::Selection as Select;

impl Select {
    pub(crate) fn one(&self, adapter: &dyn Adapter, tx: &Connection, id: i64) -> Result<Value> {
        ensure!(id > 0, "invalid ID");
        let class: String = tx
            .prepare_cached("SELECT kind FROM entities WHERE id=?")?
            .query_row([id], |r| r.get(0))
            .context("record not found")?;
        projection::project(adapter, tx, &class, self, &[id])?
            .pop()
            .context("record not found")
    }
}

impl std::ops::Deref for Query {
    type Target = QueryFields;
    fn deref(&self) -> &QueryFields {
        &self.0 .0
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryFields {
    class: String,
    #[serde(default, deserialize_with = "projection::decode")]
    select: Option<projection::Selection>,
    #[serde(default, deserialize_with = "argument")]
    search: Option<String>,
    #[serde(default, deserialize_with = "library::ids")]
    ids: Option<Vec<i64>>,
    #[serde(default, deserialize_with = "library::flag")]
    cards: Option<bool>,
    #[serde(default, deserialize_with = "clauses")]
    filters: Vec<Filter>,
    #[serde(default, deserialize_with = "group_request")]
    group: Option<GroupRequest>,
    #[serde(default, deserialize_with = "group_keys")]
    groups: Option<Vec<String>>,
    #[serde(default, deserialize_with = "clauses")]
    sort: Vec<Sort>,
    #[serde(default, deserialize_with = "choice_request")]
    choices: Option<Choices>,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}
fn default_limit() -> usize {
    40
}

fn group_keys<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    Vec::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum GroupRequest {
    Legacy(String),
    Collection(Named<CollectionQuery>),
}

fn group_request<'de, D: Deserializer<'de>>(d: D) -> Result<Option<GroupRequest>, D::Error> {
    GroupRequest::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectionQuery {
    by: Vec<String>,
    #[serde(default, deserialize_with = "projection::decode")]
    select: Option<Select>,
    #[serde(default, deserialize_with = "clauses")]
    sort: Vec<Sort>,
}

impl Query {
    fn collection(&self) -> Option<&CollectionQuery> {
        match &self.group {
            Some(GroupRequest::Collection(Named(group))) => Some(group),
            _ => None,
        }
    }

    fn axes(&self) -> &[String] {
        self.collection()
            .map(|g| g.by.as_slice())
            .or(self.groups.as_deref())
            .unwrap_or_default()
    }

    fn collection_order(&self) -> &[Sort] {
        self.collection().map_or(&self.sort, |g| &g.sort)
    }
}

fn choice_request<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Choices>, D::Error> {
    Named::<Choices>::deserialize(d).map(|x| Some(x.0))
}

// DateTime stores the original precision, including yearless dates and
// standalone times. Skip common levels, never invent missing components.
// A shorter value at the split is a separate *exact* bucket, not a prefix.
fn date_key(db: &Connection, source: &str, args: &[Sql]) -> Result<String> {
    let (first, last): (Option<String>, Option<String>) = db.query_row(
        &format!("SELECT min(v), max(v) FROM ({source})"),
        params_from_iter(args),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (Some(first), Some(last)) = (first, last) else {
        return Ok("v".into());
    };
    let common = first
        .bytes()
        .zip(last.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let levels: &[usize] = if first.starts_with("--") {
        &[4, 7]
    } else if first.as_bytes().get(2) == Some(&b':') {
        &[3, 5, 8]
    } else {
        &[4, 7, 10, 13, 16, 19]
    };
    let Some(n) = levels.iter().find(|&&n| n > common) else {
        return Ok("v".into());
    };
    // Mixed clock and calendar values can sort between one another.
    if common < 3 {
        // Include the colon so 20:xx cannot also select calendar year 2024.
        Ok("substr(v,1,CASE WHEN substr(v,3,1)=':' THEN 3 ELSE 4 END)".into())
    } else {
        Ok(format!("substr(v,1,{n})"))
    }
}

impl Query {
    fn groups(
        &self,
        adapter: &dyn Adapter,
        db: &Connection,
        g: &Field,
        from: &str,
        args: &[Sql],
        total: usize,
    ) -> Result<Option<Value>> {
        // Retain the first absent collection level, separately from a real
        // NULL-valued member. Both must be replayable by one legacy predicate.
        let source = if g.many {
            let projection = paths::projection(&[g]);
            format!(
                "SELECT c.id, {} AS v, {} AS absence FROM (SELECT c.id {from}) c {}",
                projection.values[0], projection.empty[0], projection.joins
            )
        } else {
            format!("SELECT c.id, {} AS v, 0 AS absence {from}", g.scalar_sql())
        };
        if matches!(g.kind, "Token" | "DateTime") {
            // A group value must be usable as a filter on every page. Never
            // switch a later page to raw rows because a value is too long.
            let check = format!(
                "SELECT 1 FROM ({source}) WHERE length(CAST(v AS BLOB)) > {MAX_VALUE} LIMIT 1"
            );
            ensure!(
                !db.prepare(&check)?.exists(params_from_iter(args))?,
                "group value too long"
            );
        }
        let sql = match g.kind {
            // Tile distinct integers, not the min..max span. Keep equal values
            // together and do not convert 64-bit values to floating point.
            "UInt" => format!("WITH points AS MATERIALIZED ({source}),
                tiles AS (SELECT v, ntile(10) OVER (PARTITION BY v IS NULL ORDER BY v) AS tile FROM (SELECT DISTINCT v FROM points))
                SELECT min(v),max(v),count(DISTINCT id),absence FROM points JOIN tiles USING(v)
                GROUP BY tile,absence
                UNION ALL SELECT NULL,NULL,count(DISTINCT id),absence FROM points WHERE v IS NULL GROUP BY absence
                ORDER BY 1,4"),
            "DateTime" => {
                let key = date_key(db, &source, args)?;
                format!("SELECT {key},max(v),count(DISTINCT id),absence FROM ({source}) GROUP BY 1,4 ORDER BY 1,4")
            }
            _ => {
                let count = if g.many { "count(DISTINCT id)" } else { "count(*)" };
                format!("SELECT v,v,{count},absence FROM ({source}) GROUP BY v,absence ORDER BY v,absence")
            }
        };
        let mut stmt = db.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(args))?;
        let mut groups = vec![];
        let mut ids = BTreeSet::new();
        let mut more = false;
        let mut seen = 0;
        let mut distinct = false;
        while let Some(row) = rows.next()? {
            seen += 1;
            let count = usize::try_from(row.get::<_, i64>(2)?)?;
            distinct |= count < total;
            if seen <= self.offset {
                continue;
            }
            if groups.len() == self.limit {
                more = true;
                if distinct {
                    break;
                }
                continue;
            }
            let mut filter = json!({"field": g.key, "op": "eq"});
            let absent: i64 = row.get(3)?;
            if absent != 0 && (g.nullable || g.scopes.len() > 1 || g.scopes[0].optional()) {
                let count_key = format!("{}.count", g.scopes()[absent.unsigned_abs() as usize - 1]);
                let (label, filter) = if absent < 0 {
                    ("未填写", json!({"field":count_key,"op":"missing"}))
                } else {
                    ("空集合", json!({"field":count_key,"op":"eq","value":"0"}))
                };
                groups.push(json!({"label":label,"count":count,"filter":filter}));
                continue;
            }
            let mut label = match row.get::<_, Sql>(0)? {
                Sql::Null => {
                    filter["op"] = json!("missing");
                    "未填写".into()
                }
                Sql::Integer(n) if g.kind == "Bool" => (n != 0).to_string(),
                Sql::Integer(n) => {
                    if g.kind == "Link" {
                        ids.insert(n);
                    }
                    let end: i64 = row.get(1)?;
                    if end != n {
                        filter["op"] = json!("range");
                        filter["end"] = json!(end.to_string());
                    }
                    n.to_string()
                }
                Sql::Text(s) => {
                    if g.kind == "DateTime" && s != row.get::<_, String>(1)? {
                        filter["op"] = json!("prefix");
                    }
                    s
                }
                _ => bail!("invalid group value"),
            };
            if filter["op"] != "missing" {
                filter["value"] = json!(label);
            }
            if label.is_empty() {
                label = "空字符串".into();
            }
            if let Some(end) = filter["end"].as_str() {
                label = format!("{label} – {end}");
            }
            groups.push(json!({"label":label, "count":count, "filter":filter}));
        }
        if !distinct {
            return Ok(None);
        }
        let labels = labels(adapter, db, ids)?;
        if g.kind == "Link" {
            for group in &mut groups {
                if let Some(name) = group["label"].as_str().and_then(|id| labels.get(id)) {
                    group["label"] = json!(name);
                }
            }
        }
        Ok(Some(
            json!({"total":total,"items":[],"grouped":true,"groups":groups,"labels":labels,"more":more}),
        ))
    }
}

// Distinguish absent arguments from explicit nulls.
fn argument<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
#[derive(Deserialize, Clone)]
#[serde(untagged)]
enum Filter {
    Leaf(LeafFilter),
    Member(MemberFilter),
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct MemberFilter {
    field: String,
    #[serde(deserialize_with = "clauses")]
    member: Vec<Filter>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct LeafFilter {
    field: String,
    op: String,
    #[serde(default, deserialize_with = "argument")]
    value: Option<String>,
    #[serde(default, deserialize_with = "argument")]
    end: Option<String>,
}

#[derive(Serialize, Clone)]
struct Reverse {
    field: String,
    declared: &'static str,
    source: &'static str,
    #[serde(skip)]
    batch_relation: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reverse: Option<Reverse>,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    named: Option<&'static str>,
    many: bool,
    nullable: bool,
    pub target: Option<&'static str>,
    ops: Vec<&'static str>,
    groupable: bool,
    continuous: bool,
    sortable: bool,
    group_sortable: bool,
    choices: bool,
    collection: Option<String>,
    #[serde(skip)]
    count: bool,
    #[serde(skip)]
    pub expression: Option<fn(&str) -> String>,
    #[serde(skip)]
    pub table: String,
    #[serde(skip)]
    pub column: String,
    #[serde(skip)]
    via: Vec<paths::Step>,
    scopes: Vec<paths::Collection>,
    #[serde(skip)]
    presence: Option<paths::Presence>,
}

// Compile capabilities once from the declared leaf and its container. This is
// the same descriptor used for model discovery and request validation.
pub fn add_field(
    out: &mut Vec<Field>,
    key: String,
    shape: Shape,
    table: &str,
    column: &str,
    collection: Option<&str>,
    nullable: bool,
) {
    let many = collection.is_some();
    let (shape, nullable) = match shape {
        Shape::Option(t) => (*t, true),
        t => (t, nullable),
    };
    let (kind, target) = match shape {
        Shape::Named(_, base) => (base, None),
        Shape::Atom(k) => (k, None),
        Shape::Link(t) => ("Link", Some(t)),
        _ => unreachable!("unsupported storage scalar"),
    };
    let mut ops = match kind {
        "Text" => vec!["contains"],
        "Token" | "Link" | "Bool" | "Blob" => vec!["eq"],
        "DateTime" => vec!["eq", "prefix", "gte", "lte", "range"],
        "UInt" => vec!["eq", "gte", "lte", "range"],
        // An application can expose display-only metadata without granting
        // filter, path, grouping or sorting capabilities.
        _ => vec![],
    };
    if nullable || many {
        ops.extend(["present", "missing"]);
    }
    if matches!(kind, "Text" | "Token") {
        ops.push(suffix::OP);
    }
    let continuous = matches!(kind, "DateTime" | "UInt");
    let groupable = continuous || matches!(kind, "Link" | "Bool" | "Token");
    let orderable = continuous || matches!(kind, "Text" | "Token");
    out.push(Field {
        key,
        reverse: None,
        kind,
        named: match shape {
            Shape::Named(name, _) => Some(name),
            _ => None,
        },
        target,
        many,
        nullable,
        ops,
        groupable,
        continuous,
        sortable: !many && orderable,
        group_sortable: groupable && orderable,
        choices: matches!(kind, "Token" | "Link"),
        collection: collection.map(str::to_owned),
        count: column.is_empty(),
        expression: None,
        table: table.to_owned(),
        column: column.into(),
        scopes: Vec::new(),
        presence: None,
        via: Vec::new(),
    });
}

/// Register a trusted scalar SQL expression. Its only input is the compiler's
/// SQL for the owner ID, including when reached through a collection member.
/// Never interpolate request data into the result.
pub fn add_expression(out: &mut Vec<Field>, key: &str, shape: Shape, sql: fn(&str) -> String) {
    add_field(out, key.into(), shape, "", "", None, false);
    let field = out.last_mut().unwrap();
    field.count = false;
    field.expression = Some(sql);
}

pub fn fields(adapter: &dyn Adapter, def: &Definition) -> Vec<Field> {
    fn declared(adapter: &dyn Adapter, def: &Definition, out: &mut Vec<Field>) {
        for f in def.fields {
            if let Shape::Parent(p) = f.shape {
                declared(
                    adapter,
                    adapter.schema().get(p).expect("checked parent"),
                    out,
                );
            }
        }
        adapter.query_fields(adapter.schema(), def, out);
    }
    let mut out = Vec::new();
    declared(adapter, def, &mut out);
    adapter.extra_fields(def, &mut out);
    reverse::append(adapter, def, &mut out);
    paths::collections(&mut out);
    out
}

pub fn class_model(adapter: &dyn Adapter) -> Value {
    let schema = adapter.schema();
    let classes: Vec<_> = schema.definitions.iter().filter(|d| d.kind != Kind::Value).map(|d| {
        let parent = d.fields.iter().find_map(|f| match f.shape {
            Shape::Parent(p) => Some(p), _ => None,
        });
        json!({"name": d.name, "abstract": d.kind == Kind::Abstract, "parent": parent, "fields": fields(adapter,d)})
    }).collect();
    let mut limits =
        json!({"depth":MAX_DEPTH,"filters":MAX_FILTERS,"groups":MAX_GROUPS,"sort":MAX_SORT});
    if classes.iter().any(|c| {
        c["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["scopes"].as_array().is_some_and(|s| s.len() > 1))
    }) {
        limits["memberDepth"] = json!(MAX_MEMBER_DEPTH);
    }
    let selection = json!({
        "depth": MAX_DEPTH, "nodes": projection::MAX_NODES, "rows": projection::MAX_ROWS,
        "bytes": projection::MAX_BYTES, "aliasBytes": projection::MAX_ALIAS,
        "defaultLimit":default_limit(), "maxLimit":100
    });
    json!({"definitions":schema.descriptor()["definitions"],"classes": classes, "limits":limits,
        "select":selection,"groupProjection":true,"sizeKey":SIZE_KEY,"browse":library::model()})
}

impl Field {
    fn scalar_sql(&self) -> String {
        debug_assert!(!self.many);
        self.value_sql(&BTreeMap::new())
    }

    pub fn owner(&self) -> &'static str {
        if self.many {
            "owner_id"
        } else {
            "id"
        }
    }

    fn bind(&self, text: &str, op: &str) -> Result<Sql> {
        ensure!(text.len() <= MAX_VALUE, "filter argument too long");
        if op == suffix::OP {
            suffix::validate(text)?;
        }
        Ok(match self.kind {
            "UInt" | "Link" => {
                ensure!(
                    text.bytes().all(|b| b.is_ascii_digit()),
                    "expected decimal integer"
                );
                let n = text.parse::<i64>().context("expected decimal integer")?;
                ensure!(self.kind != "Link" || n > 0, "expected positive ID");
                Sql::Integer(n)
            }
            "Bool" => Sql::Integer(match text {
                "true" => 1,
                "false" => 0,
                _ => bail!("expected boolean"),
            }),
            "Blob" => {
                let value = Value::String(text.to_owned());
                Sql::Blob(hex::decode(crate::validate::blob_hex(&value)?)?)
            }
            "Token" => {
                ensure!(!text.is_empty() && text.trim() == text, "invalid Token");
                Sql::Text(text.into())
            }
            "DateTime" if op != "prefix" => {
                ensure!(crate::date_time(text), "invalid DateTime");
                Sql::Text(text.into())
            }
            _ => Sql::Text(text.into()),
        })
    }

    fn predicate(&self, f: &LeafFilter, col: &str, args: &mut Vec<Sql>) -> Result<String> {
        let op = f.op.as_str();
        ensure!(self.ops.contains(&op), "unsupported field operation");
        ensure!(
            f.value.is_none() == matches!(op, "missing" | "present")
                && f.end.is_some() == (op == "range"),
            "invalid filter arguments"
        );
        if let Some(text) = &f.value {
            ensure!(
                !matches!(op, "contains" | "prefix") || !text.is_empty(),
                "empty search string"
            );
            let start = self.bind(text, op)?;
            if let Some(end) = &f.end {
                let end = self.bind(end, op)?;
                ensure!(
                    match (&start, &end) {
                        (Sql::Integer(a), Sql::Integer(b)) => a <= b,
                        (Sql::Text(a), Sql::Text(b)) => a <= b,
                        _ => false,
                    },
                    "invalid range"
                );
                args.extend([start, end]);
            } else {
                args.push(start);
            }
        }
        Ok(match op {
            "missing" => format!("{col} IS NULL"),
            "present" => format!("{col} IS NOT NULL"),
            "eq" => format!("{col} = ?"),
            "contains" => format!("instr({col}, ?) > 0"),
            suffix::OP => format!("ykb_suffix_any({col}, ?)"),
            "prefix" => format!("instr({col}, ?) = 1"),
            "gte" => format!("{col} >= ?"),
            "lte" => format!("{col} <= ?"),
            "range" => format!("{col} BETWEEN ? AND ?"),
            _ => unreachable!(),
        })
    }

    fn condition(&self, f: &LeafFilter, table: &str, args: &mut Vec<Sql>) -> Result<String> {
        debug_assert!(self.via.is_empty());
        if self.count || self.expression.is_some() {
            return self.predicate(f, &self.scalar_sql(), args);
        }
        if !self.many && self.table == table {
            return self.predicate(f, &format!("c.{}", self.column), args);
        }
        let predicate = self.predicate(f, &format!("f.{}", self.column), args)?;
        if self.many && !self.nullable && f.op == "missing" {
            return Ok(format!(
                "NOT EXISTS (SELECT 1 FROM {} f WHERE f.owner_id=c.id LIMIT 1)",
                self.table
            ));
        }
        // SQLite 3.51.1 can flatten EXISTS and count matching members instead
        // of owners toward the outer OFFSET. Keep collection checks correlated.
        let limit = if self.many { " LIMIT 1" } else { "" };
        Ok(format!(
            "EXISTS (SELECT 1 FROM {} f WHERE f.{}=c.id AND {predicate}{limit})",
            self.table,
            self.owner()
        ))
    }
}

fn labels(
    adapter: &dyn Adapter,
    db: &Connection,
    ids: BTreeSet<i64>,
) -> Result<BTreeMap<String, String>> {
    let mut labels = BTreeMap::new();
    if ids.is_empty() {
        return Ok(labels);
    }
    let (names, joins) = adapter.label_sql();
    let ids: Vec<_> = ids.into_iter().collect();
    for chunk in ids.chunks(500) {
        let sql = format!(
            "SELECT e.id, coalesce({names},e.kind || ' #' || e.id) FROM entities e{joins} WHERE e.id IN ({})",
            vec!["?"; chunk.len()].join(",")
        );
        let mut stmt = db.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(chunk))?;
        while let Some(row) = rows.next()? {
            labels.insert(row.get::<_, i64>(0)?.to_string(), row.get(1)?);
        }
    }
    Ok(labels)
}

pub fn execute(adapter: &dyn Adapter, db: &Connection, query: Query) -> Result<Value> {
    let tx = db.unchecked_transaction()?;
    let result = in_transaction(adapter, &tx, query)?;
    tx.commit()?;
    Ok(result)
}

struct Prepared {
    fields: Vec<Field>,
    filter_count: usize,
    from: String,
    args: Vec<Sql>,
}

fn prepare(adapter: &dyn Adapter, tx: &Connection, query: &Query) -> Result<Prepared> {
    ensure!(
        (1..=100).contains(&query.limit) && query.offset <= i64::MAX as usize,
        "invalid page"
    );
    ensure!(query.filters.len() <= MAX_FILTERS, "too many filters");
    let legacy = matches!(query.group, Some(GroupRequest::Legacy(_)));
    ensure!(
        query.select.is_none() || (query.choices.is_none() && !legacy && query.cards != Some(true)),
        "select cannot be combined with cards, choices or legacy group"
    );
    ensure!(
        !legacy
            || (query.groups.is_none()
                && query.sort.is_empty()
                && query.choices.is_none()
                && query.search.is_none()
                && query.ids.is_none()
                && query.cards.is_none()),
        "conflicting group modes"
    );
    if let Some(collection) = query.collection() {
        ensure!(
            !collection.by.is_empty()
                && query.groups.is_none()
                && query.choices.is_none()
                && query.cards != Some(true),
            "invalid collection query"
        );
    }
    let (table, direct) = library::root(adapter, &query.class)?;
    let (fields, filter_count) = paths::requested(adapter, direct, query)?;
    let field = |key: &str| {
        fields
            .iter()
            .find(|f| f.key == key)
            .context("invalid field for class")
    };
    let keys = query.axes();
    ensure!(keys.len() <= MAX_GROUPS, "too many groups");
    let mut grouped = BTreeSet::new();
    for key in keys {
        let f = field(key)?;
        ensure!(f.groupable, "field is not groupable");
        ensure!(grouped.insert(key), "duplicate group");
    }
    let validate_order = |rules: &[Sort], collection: bool| -> Result<()> {
        ensure!(rules.len() <= MAX_SORT, "too many sort fields");
        let mut sorted = BTreeSet::new();
        for sort in rules {
            ensure!(
                matches!(sort.dir.as_str(), "asc" | "desc") && sorted.insert(&sort.field),
                "invalid sort"
            );
            let allowed = if collection {
                sort.field == SIZE_KEY
                    || (grouped.contains(&sort.field) && field(&sort.field)?.group_sortable)
            } else {
                field(&sort.field)?.sortable
            };
            ensure!(allowed, "invalid sort");
        }
        Ok(())
    };
    validate_order(
        &query.sort,
        query.collection().is_none() && !keys.is_empty(),
    )?;
    if let Some(collection) = query.collection() {
        validate_order(&collection.sort, true)?;
        // Validate both result shapes, even on empty or terminal pages. Do
        // not read member objects in order to build a collection preview.
        if let Some(select) = &collection.select {
            projection::project_groups(adapter, tx, &fields, keys, select, &mut [])?;
        }
        if let Some(select) = &query.select {
            projection::project(adapter, tx, &query.class, select, &[])?;
        }
    }
    let (from, args) = query.scope(adapter, &table, &fields)?;
    suffix::register(tx, query)?;
    Ok(Prepared {
        fields,
        filter_count,
        from,
        args,
    })
}

pub(crate) fn validate_saved(adapter: &dyn Adapter, tx: &Connection, bytes: &[u8]) -> Result<()> {
    // Only the replayable browser state may be saved. In particular this is
    // not a vehicle for persisting arbitrary HTTP requests or response data.
    let object: BTreeMap<String, de::IgnoredAny> = serde_json::from_slice(bytes)?;
    ensure!(
        object.keys().all(|k| matches!(
            k.as_str(),
            "class" | "search" | "filters" | "groups" | "group" | "sort" | "offset" | "select"
        )),
        "unsupported saved field"
    );
    // Reparse the original input, not the Value: serde deny_unknown_fields
    // and duplicate field errors at every level must remain observable.
    let query: Query = serde_json::from_slice(bytes)?;
    ensure!(
        query.offset.is_multiple_of(default_limit())
            && query.offset as u64 <= 9_007_199_254_740_991u64 - default_limit() as u64,
        "invalid saved page"
    );
    ensure!(
        !matches!(query.group, Some(GroupRequest::Legacy(_))),
        "unsupported saved group"
    );
    prepare(adapter, tx, &query)?;
    if let Some(select) = query.collection().and_then(|g| g.select.as_ref()) {
        select.check_browser()?;
    }
    if let Some(select) = &query.select {
        select.check_browser()?;
        if query.collection().is_none() {
            projection::project(adapter, tx, &query.class, select, &[])?;
        }
    }
    Ok(())
}

pub(crate) fn in_transaction(
    adapter: &dyn Adapter,
    tx: &Connection,
    query: Query,
) -> Result<Value> {
    let Prepared {
        fields,
        filter_count,
        from,
        args,
    } = prepare(adapter, tx, &query)?;
    let keys = query.axes();
    let field = |key: &str| {
        fields
            .iter()
            .find(|f| f.key == key)
            .context("invalid field for class")
    };
    let group = match &query.group {
        Some(GroupRequest::Legacy(key)) => Some(field(key)?),
        _ => None,
    };
    if let Some(g) = group {
        ensure!(g.via.is_empty() && g.groupable, "field is not groupable");
    }
    if let Some(req) = &query.choices {
        let f = field(&req.field)?;
        ensure!(
            keys.is_empty() && query.sort.is_empty() && query.cards.is_none() && f.choices,
            "invalid choice request"
        );
        return choices::page(adapter, tx, f, &from, &args, req, &fields, &query);
    }
    let count = || -> Result<usize> {
        Ok(usize::try_from(tx.query_row(
            &format!("SELECT count(*) {from}"),
            params_from_iter(&args),
            |r| r.get::<_, i64>(0),
        )?)?)
    };
    // A literal search or expression filter can touch every row.
    // Do that once for ordinary record pages, including sorted ones.
    // Groups still need the cardinality before projection for their caps.
    fn uses_expression(filters: &[Filter], fields: &[Field]) -> bool {
        filters.iter().any(|f| match f {
            Filter::Leaf(leaf) => fields
                .iter()
                .any(|x| x.key == leaf.field && x.expression.is_some()),
            Filter::Member(block) => uses_expression(&block.member, fields),
        })
    }
    let count_in_page = keys.is_empty()
        && (query.search.is_some()
            || uses_expression(&query.filters, &fields)
            || (group.is_none() && suffix::used(&query.filters)));
    let mut total = if count_in_page { 0 } else { count()? };
    if !keys.is_empty() {
        if let Some(page) = query.compound(
            adapter,
            tx,
            keys,
            &fields,
            &from,
            &args,
            total,
            filter_count,
        )? {
            return Ok(page);
        }
    }
    if let Some(g) = group {
        // In particular, an exact member selection must not re-offer that
        // member (or cycle through all the other members of this record).
        let exact = query
                .filters
                .iter()
                .any(|f| matches!(f,Filter::Leaf(k) if k.field == g.key && matches!(k.op.as_str(), "eq" | "missing")));
        if total > 1 && !exact && filter_count < MAX_FILTERS {
            if let Some(page) = query.groups(adapter, tx, g, &from, &args, total)? {
                return Ok(page);
            }
        }
    }
    let mut ids = BTreeSet::new();
    let mut items = vec![];
    let mut roots = BTreeSet::new();
    let mut page_ids = Vec::with_capacity(query.limit);
    let order = ordering::record_order(tx, &fields, &query)?;
    let extra = if count_in_page {
        ",count(*) OVER ()"
    } else {
        ""
    };
    let sql = format!("SELECT c.id{extra} {from} ORDER BY {order} LIMIT ? OFFSET ?");
    let bounds = [
        Sql::Integer(query.limit as i64),
        Sql::Integer(query.offset as i64),
    ];
    for row in tx
        .prepare(&sql)?
        .query_map(params_from_iter(args.iter().chain(&bounds)), |r| {
            let n = count_in_page.then(|| r.get::<_, i64>(1)).transpose()?;
            Ok((r.get(0)?, n))
        })?
    {
        let (id, n) = row?;
        if let Some(n) = n {
            total = usize::try_from(n)?;
        }
        page_ids.push(id);
    }
    // Release the root statement before registering nested sort keys. A
    // projection never loads a full root just to discard most of its data.
    if let Some(selection) = &query.select {
        items = projection::project(adapter, tx, &query.class, selection, &page_ids)?;
    } else {
        for id in page_ids {
            if query.cards == Some(true) {
                roots.insert(id);
            }
            items.push(adapter.load(tx, id, &mut ids)?);
        }
    }
    if count_in_page && items.is_empty() && query.offset != 0 {
        // An offset beyond the last row has no window value to read.
        total = count()?;
    }
    let labels = labels(adapter, tx, ids)?;
    let mut page = json!({"total": total, "items": items, "groups": [], "grouped": false,
            "more": total.saturating_sub(query.offset) > items.len(), "labels": labels});
    if query.cards == Some(true) {
        page["cards"] = json!(adapter.cards(tx, &roots)?);
    }

    Ok(page)
}
