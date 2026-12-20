//! Compile only the requested link paths. All identifiers originate in the
//! model. A binding is one real collection member, never an entire owner.
use super::*;

type Bindings = BTreeMap<String, String>;

/// Absence of a container is not the same as a present empty collection.
#[derive(Clone)]
pub(super) struct Presence {
    table: String,
    bits: Vec<String>,
}

fn guarded_owner(owner: &str, parent: Option<&str>, presence: Option<&Presence>) -> String {
    let Some(presence) = presence else {
        return owner.into();
    };
    let present = if let Some(alias) = parent {
        presence
            .bits
            .iter()
            .map(|bit| format!("{alias}.{bit}"))
            .collect::<Vec<_>>()
            .join(" AND ")
    } else {
        format!(
            "(SELECT {} FROM {} WHERE id={owner})",
            presence.bits.join(" AND "),
            presence.table
        )
    };
    format!("(CASE WHEN {present} THEN {owner} END)")
}

/// Each count points to its collection table and, for nested collections,
/// the enclosing member. Use that plan rather than parsing identifiers.
#[derive(Clone, Serialize)]
#[serde(transparent)]
pub(super) struct Collection {
    key: String,
    #[serde(skip)]
    table: String,
    #[serde(skip)]
    presence: Option<Presence>,
}

impl Collection {
    pub(super) fn optional(&self) -> bool {
        self.presence.is_some()
    }
}

pub(super) fn collections(fields: &mut [Field]) {
    let parents: BTreeMap<_, _> = fields
        .iter()
        .filter(|f| f.count)
        .map(|f| {
            (
                f.key.strip_suffix(".count").unwrap().to_owned(),
                (f.table.clone(), f.collection.clone(), f.presence.clone()),
            )
        })
        .collect();
    for field in fields {
        let mut next = field.collection.as_ref();
        while let Some(key) = next {
            let (table, parent, presence) = &parents[key];
            field.scopes.push(Collection {
                key: key.clone(),
                table: table.clone(),
                presence: presence.clone(),
            });
            next = parent.as_ref();
        }
        field.scopes.reverse();
    }
}

#[derive(Clone)]
pub(super) struct Step {
    table: String,
    column: String,
    scopes: Vec<Collection>,
}

pub(super) struct Scope {
    pub(super) key: String,
    pub(super) table: String,
    owner: String,
    parent: Option<String>,
}

impl Scope {
    pub(super) fn matching(&self, alias: &str) -> String {
        let mut sql = format!("{alias}.owner_id={}", self.owner);
        if let Some(parent) = &self.parent {
            sql += &format!(" AND {alias}.parent_path={parent}.path");
        }
        sql
    }
}

fn column(
    table: &str,
    col: &str,
    scopes: &[Collection],
    owner: &str,
    bindings: &Bindings,
) -> String {
    if let Some(scope) = scopes.last() {
        format!("{}.{col}", bindings[&scope.key])
    } else {
        format!("(SELECT {col} FROM {table} WHERE id={owner})")
    }
}

impl Field {
    /// Require all enclosing optional containers to be present for this count.
    pub fn require_presence(&mut self, table: &str, bits: &[String]) {
        debug_assert!(self.count);
        if bits.is_empty() {
            return;
        }
        self.presence = Some(Presence {
            table: table.into(),
            bits: bits.to_vec(),
        });
        self.nullable = true;
        if !self.ops.contains(&"missing") {
            self.ops.extend(["present", "missing"]);
        }
    }

    pub(super) fn scopes(&self) -> Vec<&str> {
        self.via
            .iter()
            .flat_map(|s| &s.scopes)
            .chain(&self.scopes)
            .map(|s| s.key.as_str())
            .collect()
    }

    fn walk(
        &self,
        bindings: &Bindings,
        mut visit: impl FnMut(&Collection, &str, Option<&str>),
    ) -> String {
        let mut owner = "c.id".to_owned();
        for step in self.via.iter().map(Some).chain([None]) {
            let scopes = step.map_or(&self.scopes, |s| &s.scopes);
            let mut parent = None;
            for scope in scopes {
                visit(scope, &owner, parent);
                let Some(alias) = bindings.get(&scope.key) else {
                    return owner;
                };
                parent = Some(alias.as_str());
            }
            if let Some(step) = step {
                owner = column(&step.table, &step.column, scopes, &owner, bindings);
            }
        }
        owner
    }
    pub(super) fn members(&self, bindings: &Bindings) -> Vec<Scope> {
        let mut scopes = Vec::new();
        self.walk(bindings, |scope, owner, parent| {
            scopes.push(Scope {
                key: scope.key.clone(),
                table: scope.table.clone(),
                owner: guarded_owner(owner, parent, scope.presence.as_ref()),
                parent: parent.map(str::to_owned),
            })
        });
        scopes
    }
    /// Count and explicit member blocks use exactly the same correlation.
    pub(super) fn counted_scope(&self, bindings: &Bindings) -> Scope {
        Scope {
            key: self.key.strip_suffix(".count").unwrap().to_owned(),
            table: self.table.clone(),
            owner: guarded_owner(
                &self.owner_sql(bindings),
                self.collection.as_ref().map(|k| bindings[k].as_str()),
                self.presence.as_ref(),
            ),
            parent: self.collection.as_ref().map(|k| bindings[k].clone()),
        }
    }
    fn owner_sql(&self, bindings: &Bindings) -> String {
        self.walk(bindings, |_, _, _| {})
    }
    pub(super) fn value_sql(&self, bindings: &Bindings) -> String {
        if self.count {
            let scope = self.counted_scope(bindings);
            let count = format!(
                "(SELECT count(*) FROM {} cnt WHERE {})",
                self.table,
                scope.matching("cnt")
            );
            return if self.nullable {
                format!("CASE WHEN {} IS NOT NULL THEN {count} END", scope.owner)
            } else {
                count
            };
        }
        let owner = self.owner_sql(bindings);
        if let Some(expression) = self.expression {
            return expression(&owner);
        }
        column(&self.table, &self.column, &self.scopes, &owner, bindings)
    }
}

pub(super) fn resolve(adapter: &dyn Adapter, root: &[Field], path: &str) -> Result<Field> {
    ensure!(path.len() <= 512, "invalid field for class");
    let mut segments = path.split('>');
    let base = segments.next().unwrap();
    let mut f = root
        .iter()
        .find(|f| f.key == base)
        .context("invalid field for class")?
        .clone();
    for (depth, segment) in segments.enumerate() {
        ensure!(depth < MAX_DEPTH, "invalid field for class");
        let target = f
            .target
            .and_then(|t| adapter.schema().get(t))
            .context("invalid field for class")?;
        let mut next = fields(adapter, target)
            .into_iter()
            .find(|x| x.key == segment && !x.ops.is_empty())
            .context("invalid field for class")?;
        if let Some(key) = &mut next.collection {
            *key = format!("{}>{key}", f.key);
            for scope in &mut next.scopes {
                scope.key = format!("{}>{}", f.key, scope.key);
            }
        } else {
            next.nullable |= f.nullable;
        }
        next.many |= f.many;
        if next.many {
            next.sortable = false;
        }
        if (next.nullable || next.many) && !next.ops.contains(&"missing") {
            next.ops.extend(["present", "missing"]);
        }
        next.key = format!("{}>{segment}", f.key);
        next.via = f.via;
        next.via.push(Step {
            table: f.table,
            column: f.column,
            scopes: f.scopes,
        });
        f = next;
    }
    Ok(f)
}

fn filter_keys(
    filters: &[Filter],
    level: usize,
    keys: &mut BTreeSet<String>,
    leaves: &mut usize,
) -> Result<()> {
    ensure!(level <= MAX_MEMBER_DEPTH, "invalid member");
    ensure!(filters.len() <= MAX_FILTERS, "too many filters");
    for filter in filters {
        match filter {
            Filter::Leaf(leaf) => {
                *leaves += 1;
                ensure!(*leaves <= MAX_FILTERS, "too many filters");
                keys.insert(leaf.field.clone());
            }
            Filter::Member(block) => {
                ensure!(
                    !block.member.is_empty() && block.field.len() <= 512,
                    "invalid member"
                );
                keys.insert(format!("{}.count", block.field));
                filter_keys(&block.member, level + 1, keys, leaves)?;
            }
        }
    }
    Ok(())
}

pub(super) fn requested(
    adapter: &dyn Adapter,
    mut out: Vec<Field>,
    q: &Query,
) -> Result<(Vec<Field>, usize)> {
    let mut keys = BTreeSet::new();
    let mut leaves = 0;
    filter_keys(&q.filters, 0, &mut keys, &mut leaves)?;
    if let Some(req) = &q.choices {
        // The editor may repeat the already active block here. It narrows
        // suggestions only; it does not consume additional filter slots.
        let mut context_count = 0;
        filter_keys(&req.within, 0, &mut keys, &mut context_count)?;
        keys.insert(req.field.clone());
    }
    let groups = q.groups.as_deref().unwrap_or_default();
    ensure!(groups.len() <= MAX_GROUPS, "too many groups");
    ensure!(q.sort.len() <= MAX_SORT, "too many sort fields");
    keys.extend(groups.iter().cloned());
    keys.extend(
        q.sort
            .iter()
            .filter(|s| s.field != SIZE_KEY)
            .map(|s| s.field.clone()),
    );
    let direct = out.len();
    for key in keys {
        if !key.contains('>') {
            continue;
        }
        if out.iter().any(|f| f.key == key) {
            continue;
        }
        let f = resolve(adapter, &out[..direct], &key)?;
        for scope in f.scopes() {
            let count = format!("{scope}.count");
            if !out.iter().any(|s| s.key == count) {
                out.push(resolve(adapter, &out[..direct], &count)?);
            }
        }
        out.push(f);
    }
    Ok((out, leaves))
}

pub(super) struct Projection {
    pub(super) joins: String,
    pub(super) values: Vec<String>,
    pub(super) empty: Vec<String>,
    pub(super) bindings: Bindings,
}

// One alias per collection prefix, reused by all axes passing through it.
// LEFT JOIN keeps the root when the collection has no members; distinguish
// this from a real member whose leaf is missing and an unreachable parent.
pub(super) fn projection(fields: &[&Field]) -> Projection {
    let mut bindings = Bindings::new();
    for f in fields {
        for key in f.scopes() {
            let id = bindings.len();
            bindings
                .entry(key.to_string())
                .or_insert_with(|| format!("g{id}"));
        }
    }
    let mut joins = String::new();
    let mut joined = BTreeSet::new();
    let mut empty = Vec::new();
    let mut values = Vec::new();
    for f in fields {
        let mut cases = String::new();
        for (i, scope) in f.members(&bindings).into_iter().enumerate() {
            let alias = &bindings[&scope.key];
            if joined.insert(scope.key.clone()) {
                joins += &format!(
                    " LEFT JOIN {} {alias} ON {}",
                    scope.table,
                    scope.matching(alias)
                );
            }
            let n = i + 1;
            cases += &format!(
                " WHEN {alias}.owner_id IS NULL THEN CASE WHEN {} IS NULL THEN -{n} ELSE {n} END",
                scope.owner
            );
        }
        empty.push(if cases.is_empty() {
            "0".to_string()
        } else {
            format!("CASE{cases} ELSE 0 END")
        });
        values.push(f.value_sql(&bindings));
    }
    Projection {
        joins,
        values,
        empty,
        bindings,
    }
}

// Reconstruct the exact member scopes that produced this group. A new click
// never reuses an existing filter block, even if the paths happen to match.
pub(super) fn replay(parts: &[Value], fields: &[Field]) -> Result<Vec<Value>> {
    type Term<'a> = (Vec<&'a str>, Value);
    fn tree(terms: Vec<Term<'_>>, depth: usize) -> Vec<Value> {
        let mut siblings = BTreeMap::<_, Vec<_>>::new();
        let mut out = Vec::new();
        for (path, leaf) in terms {
            if let Some(scope) = path.get(depth) {
                siblings.entry(*scope).or_default().push((path, leaf));
            } else if !out.contains(&leaf) {
                out.push(leaf);
            }
        }
        for (key, mut children) in siblings {
            if depth == 0 && children.len() == 1 {
                out.push(children.pop().unwrap().1);
            } else {
                out.push(json!({"field":key,"member":tree(children,depth+1)}));
            }
        }
        out
    }
    let mut terms = vec![];
    for part in parts {
        let leaf = &part["filter"];
        if leaf.is_null() {
            continue;
        }
        let f = fields
            .iter()
            .find(|f| f.key == leaf["field"])
            .context("invalid replay path")?;
        terms.push((f.scopes(), leaf.clone()));
    }
    Ok(tree(terms, 0))
}
