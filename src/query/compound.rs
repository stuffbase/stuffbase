//! Compound grouping projects only IDs and selected columns, never entity bodies.
use super::*;
use std::{cmp::Ordering, rc::Rc};

const MAX_COMBINATIONS: usize = 250_000;
// A product of repeated lists may never reach the distinct-tuple limit.
const MAX_JOIN_ROWS: usize = 1_000_000;

// The display name of a link is not its identity. Keep the sortable, exact
// storage value until pagination, sharing text across Cartesian products.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
enum Key {
    // Signed, one-based scope index. Negative means the owner link was absent.
    Empty(i8),
    Missing,
    Integer(i64),
    Text(Rc<str>),
}

impl Key {
    fn read(value: Sql) -> Result<Self> {
        match value {
            Sql::Null => Ok(Self::Missing),
            Sql::Integer(n) => Ok(Self::Integer(n)),
            Sql::Text(s) => {
                ensure!(s.len() <= MAX_VALUE, "group value too long");
                Ok(Self::Text(s.into()))
            }
            _ => bail!("invalid group value"),
        }
    }

    fn text(&self, field: &Field) -> Option<String> {
        match self {
            Self::Empty(_) | Self::Missing => None,
            Self::Integer(n) if field.kind == "Bool" => Some((*n != 0).to_string()),
            Self::Integer(n) => Some(n.to_string()),
            Self::Text(s) => Some(s.to_string()),
        }
    }
}

#[derive(Default)]
struct Partition {
    owners: Vec<i64>,
    points: Vec<Vec<Sql>>,
}

// Filter roots first. Projection shares a join for each member scope, without
// restricting that join to the members that happened to match the filters.
fn partitions(
    db: &Connection,
    dimensions: &[&Field],
    from: &str,
    args: &[Sql],
) -> Result<BTreeMap<Vec<Key>, Partition>> {
    let projection = paths::projection(dimensions);
    // Keep any index-driven filtering inside the root ID list. Sorting a
    // materialized product before rows.next() would defeat the scan limit.
    let product = projection.bindings.len() > 1;
    let source = if product {
        format!(
            "entities c {} WHERE c.id IN (SELECT c.id {from})",
            projection.joins
        )
    } else {
        format!("(SELECT c.id {from}) c {}", projection.joins)
    };
    let mut stmt = db.prepare(&format!(
        "SELECT c.id, {}, {} FROM {source} ORDER BY c.id",
        projection.values.join(","),
        projection.empty.join(","),
    ))?;
    let mut rows = stmt.query(params_from_iter(args))?;
    let mut remaining = MAX_COMBINATIONS;
    let mut partitions = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut texts = BTreeSet::<Rc<str>>::new();
    let many = !projection.bindings.is_empty();
    let mut owner = None;
    let mut scanned = 0;
    while let Some(row) = rows.next()? {
        if product {
            scanned += 1;
            ensure!(scanned <= MAX_JOIN_ROWS, "too many combinations");
        }
        let id = row.get::<_, i64>(0)?;
        if owner != Some(id) {
            seen.clear();
            texts.clear();
            owner = Some(id);
        }
        let mut point = vec![];
        let mut key = Vec::with_capacity(dimensions.len());
        for (i, f) in dimensions.iter().enumerate() {
            let empty = row.get::<_, i8>(1 + dimensions.len() + i)?;
            if empty != 0 {
                key.push(Key::Empty(empty));
                if f.continuous {
                    point.push(Sql::Null);
                }
                continue;
            }
            let value: Sql = row.get(i + 1)?;
            if f.continuous {
                point.push(value.clone());
            }
            let mut value = Key::read(value)?;
            if many && !f.continuous {
                if let Key::Text(text) = &mut value {
                    if let Some(shared) = texts.get(text) {
                        *text = shared.clone();
                    } else {
                        texts.insert(text.clone());
                    }
                }
            }
            key.push(value);
        }
        if many && !seen.insert(key.clone()) {
            continue;
        }
        remaining = remaining.checked_sub(1).context("too many combinations")?;
        // Let the clusterer handle real NULLs. An empty scope is a separate
        // partition even on a continuous axis: its replay predicate differs.
        for (f, value) in dimensions.iter().zip(&mut key) {
            if f.continuous && !matches!(value, Key::Empty(_)) {
                *value = Key::Missing;
            }
        }
        let partition = partitions.entry(key).or_insert_with(Partition::default);
        partition.owners.push(id);
        if !point.is_empty() {
            partition.points.push(point);
        }
    }
    Ok(partitions)
}

fn part(field: &Field, start: &Key, end: &Key, links: &mut BTreeSet<i64>) -> Value {
    let key = &field.key;
    let (label, filter) = match (start, start.text(field)) {
        (Key::Empty(level), _) => {
            let scope = field.scopes()[usize::from(level.unsigned_abs()) - 1];
            let count = format!("{scope}.count");
            if *level < 0 {
                ("无父引用".into(), json!({"field":count,"op":"missing"}))
            } else {
                (
                    "空集合".into(),
                    json!({"field":count,"op":"eq","value":"0"}),
                )
            }
        }
        (_, None) => ("未填写".into(), json!({"field":key,"op":"missing"})),
        (_, Some(value)) if start != end => {
            let end = end.text(field).expect("non-null upper bound");
            (
                format!("{value} – {end}"),
                json!({"field":key,"op":"range","value":value,"end":end}),
            )
        }
        (_, Some(value)) => {
            if let ("Link", Key::Integer(n)) = (field.kind, start) {
                links.insert(*n);
            }
            let label = if value.is_empty() {
                "空字符串".into()
            } else {
                value.clone()
            };
            (label, json!({"field":key,"op":"eq","value":value}))
        }
    };
    json!({"field":key,"label":label,"filter":filter})
}

struct Group {
    count: usize,
    bounds: Vec<(Key, Key)>,
    // Carry only three owners through sorting, not their bodies. Zero is
    // outside the ID domain. Card projection waits until after pagination.
    samples: [i64; 3],
}

impl Partition {
    fn group(&self, dimensions: &[&Field], discrete: &[Key], members: &[usize]) -> Result<Group> {
        let mut bounds = Vec::with_capacity(dimensions.len());
        let mut axis = 0;
        for (f, value) in dimensions.iter().zip(discrete) {
            if !f.continuous || matches!(value, Key::Empty(_)) {
                bounds.push((value.clone(), value.clone()));
            } else {
                // Use storage ordering, not the clustering distance or a
                // floating-point conversion, for the inclusive bounds.
                let mut lower = Key::read(self.points[members[0]][axis].clone())?;
                let mut upper = lower.clone();
                for &i in &members[1..] {
                    let value = Key::read(self.points[i][axis].clone())?;
                    lower = lower.min(value.clone());
                    upper = upper.max(value);
                }
                bounds.push((lower, upper));
            }
            axis += usize::from(f.continuous);
        }
        let mut samples = [0; 3];
        let count = if self.points.is_empty() {
            // One distinct projection per owner in a discrete partition.
            for (slot, &id) in samples.iter_mut().zip(&self.owners) {
                *slot = id;
            }
            self.owners.len()
        } else {
            let owners = members
                .iter()
                .map(|&i| self.owners[i])
                .collect::<BTreeSet<_>>();
            for (slot, &id) in samples.iter_mut().zip(&owners) {
                *slot = id;
            }
            owners.len()
        };
        Ok(Group {
            count,
            bounds,
            samples,
        })
    }
}

fn sort_groups(groups: &mut [Group], dimensions: &[&Field], query: &Query) {
    let priorities: Vec<_> = query
        .collection_order()
        .iter()
        .map(|rule| {
            let axis = (rule.field != SIZE_KEY).then(|| {
                dimensions
                    .iter()
                    .position(|f| f.key == rule.field)
                    .expect("validated group axis")
            });
            (axis, rule.dir == "desc")
        })
        .collect();
    // Preserve the canonical partition/cluster order on ties. Missing values
    // stay last even when comparison of the non-missing values is reversed.
    groups.sort_by(|a, b| {
        for &(axis, desc) in &priorities {
            let cmp = if let Some(i) = axis {
                let (lo_a, hi_a) = &a.bounds[i];
                let (lo_b, hi_b) = &b.bounds[i];
                match if desc { (hi_a, hi_b) } else { (lo_a, lo_b) } {
                    (Key::Missing | Key::Empty(_), Key::Missing | Key::Empty(_)) => continue,
                    (Key::Missing | Key::Empty(_), _) => return Ordering::Greater,
                    (_, Key::Missing | Key::Empty(_)) => return Ordering::Less,
                    (Key::Text(x), Key::Text(y)) if dimensions[i].kind == "DateTime" => {
                        ordering::date(x, y, desc)
                    }
                    (Key::Text(x), Key::Text(y)) => ordering::text(x, y),
                    (x, y) => x.cmp(y),
                }
            } else {
                a.count.cmp(&b.count)
            };
            if !cmp.is_eq() {
                return if desc { cmp.reverse() } else { cmp };
            }
        }
        Ordering::Equal
    });
}

impl Query {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compound(
        &self,
        adapter: &dyn Adapter,
        db: &Connection,
        keys: &[String],
        fields: &[Field],
        from: &str,
        args: &[Sql],
        total: usize,
        filter_count: usize,
    ) -> Result<Option<Value>> {
        let mut dimensions: Vec<_> = fields.iter().filter(|f| keys.contains(&f.key)).collect();
        if filter_count + keys.len() > MAX_FILTERS
            || dimensions
                .iter()
                .any(|f| f.scopes().len() > MAX_MEMBER_DEPTH)
        {
            // Return the matching rows rather than offer an unrepresentable drill-down.
            return Ok(None);
        }
        let continuous_only = dimensions.iter().all(|f| f.continuous);
        if total == 0 || (continuous_only && total <= cluster::PAGE) {
            return Ok(None);
        }
        // Resolve tie-breaks identically regardless of the display order.
        dimensions.sort_by_key(|f| &f.key);
        ensure!(total <= MAX_COMBINATIONS, "too many combinations");
        let mut groups = vec![];
        let sorted = !self.collection_order().is_empty();
        let mut skip = if sorted { 0 } else { self.offset };
        let mut more = false;
        let partitions = partitions(db, &dimensions, from, args)?;
        let mut split = if dimensions.iter().any(|f| f.continuous) {
            cluster::split(
                partitions
                    .values()
                    .map(|p| (p.points.as_slice(), p.owners.as_slice())),
            )?
            .into_iter()
        } else {
            Vec::new().into_iter()
        };
        if continuous_only && split.len() == 1 && split.as_slice()[0].len() == 1 {
            return Ok(None);
        }
        'page: for (key, partition) in partitions {
            let clusters = split.next().unwrap_or_else(|| vec![Vec::new()]);
            for members in clusters {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                if !sorted && groups.len() == self.limit {
                    more = true;
                    break 'page;
                }
                groups.push(partition.group(&dimensions, &key, &members)?);
            }
        }
        if sorted {
            sort_groups(&mut groups, &dimensions, self);
            more = groups.len().saturating_sub(self.offset) > self.limit;
            skip = self.offset;
        }
        let mut links = BTreeSet::new();
        let page: Vec<_> = groups.into_iter().skip(skip).take(self.limit).collect();
        let mut projected =
            if let Some(selection) = self.select.as_ref().filter(|_| self.collection().is_none()) {
                // Keep repetitions across buckets in the aggregate result budget.
                let ids: Vec<_> = page
                    .iter()
                    .flat_map(|g| g.samples)
                    .filter(|&id| id != 0)
                    .collect();
                Some(projection::project(adapter, db, &self.class, selection, &ids)?.into_iter())
            } else {
                None
            };
        let cards = if self.cards == Some(true) {
            let ids = page
                .iter()
                .flat_map(|g| g.samples)
                .filter(|&id| id != 0)
                .collect();
            Some(adapter.cards(db, &ids)?)
        } else {
            None
        };
        let mut groups: Vec<_> = page
            .into_iter()
            .map(|group| {
                let parts: Vec<_> = dimensions
                    .iter()
                    .zip(group.bounds)
                    .map(|(f, (lower, upper))| part(f, &lower, &upper, &mut links))
                    .collect();
                let filters = paths::replay(&parts, fields)?;
                let mut result = json!({"parts":parts,"count":group.count,"filters":filters});
                if let Some(rows) = &mut projected {
                    let count = group.samples.iter().take_while(|&&id| id != 0).count();
                    result["samples"] = Value::Array(rows.by_ref().take(count).collect());
                } else if let Some(cards) = &cards {
                    let mut samples = Vec::new();
                    for id in group.samples.into_iter().take_while(|&id| id != 0) {
                        samples.push(
                            cards
                                .get(&id.to_string())
                                .context("missing sample")?
                                .clone(),
                        );
                    }
                    result["samples"] = Value::Array(samples);
                }
                Ok(result)
            })
            .collect::<Result<_>>()?;
        let labels = if self.collection().is_none() {
            labels(adapter, db, links)?
        } else {
            BTreeMap::new()
        };
        for group in &mut groups {
            let parts = group["parts"].as_array_mut().unwrap();
            for (f, part) in dimensions.iter().zip(parts.iter_mut()) {
                if f.kind == "Link" {
                    if let Some(name) = part["filter"]["value"]
                        .as_str()
                        .and_then(|id| labels.get(id))
                    {
                        part["label"] = json!(name);
                    }
                }
            }
            parts.sort_by_key(|p| keys.iter().position(|k| p["field"] == *k));
        }
        if let Some(collection) = self.collection() {
            let default;
            let selection = match &collection.select {
                Some(select) => select,
                None => {
                    default = Select::axes(keys);
                    &default
                }
            };
            projection::project_groups(adapter, db, fields, keys, selection, &mut groups)?;
        }
        Ok(Some(
            json!({"total":total,"items":[],"grouped":true,"groups":groups,"labels":labels,"more":more}),
        ))
    }
}
