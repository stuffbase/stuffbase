//! A block binds one real collection row for all of its children. Siblings
//! never inherit that binding, even when they name the same collection.
use super::{Field, Filter, LeafFilter, Sql};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;

type Bindings = BTreeMap<String, String>;

pub(super) fn compile(
    filters: &[Filter],
    fields: &[Field],
    table: &str,
    args: &mut Vec<Sql>,
) -> Result<String> {
    conjunction(filters, fields, table, &Bindings::new(), args)
}

// Absolute keys identify the entire chain. Requiring an exact scope match
// rejects both skipped layers and references back out of a member block.
fn check_scope(field: &Field, bindings: &Bindings) -> Result<()> {
    let scopes = field.scopes();
    ensure!(
        scopes.len() == bindings.len() && scopes.iter().all(|&key| bindings.contains_key(key)),
        "invalid member scope"
    );
    Ok(())
}

// SQLite 3.51.1 can flatten unbounded EXISTS and apply the outer OFFSET to
// matching members instead of distinct owners. Keep every level correlated.
fn exists(scope: &super::paths::Scope, alias: &str, body: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM {} {alias} WHERE {} AND {body} LIMIT 1)",
        scope.table,
        scope.matching(alias)
    )
}

pub(super) fn conjunction(
    filters: &[Filter],
    fields: &[Field],
    table: &str,
    bindings: &Bindings,
    args: &mut Vec<Sql>,
) -> Result<String> {
    let lookup = |key: &str| {
        fields
            .iter()
            .find(|f| f.key == key)
            .context("invalid field for class")
    };
    let mut terms = Vec::with_capacity(filters.len());
    for filter in filters {
        terms.push(match filter {
            Filter::Member(block) => {
                ensure!(!block.member.is_empty(), "empty member block");
                let count = lookup(&format!("{}.count", block.field))?;
                ensure!(count.count, "expected a collection");
                check_scope(count, bindings)?;
                let alias = format!("m{}", bindings.len());
                let mut nested = bindings.clone();
                nested.insert(block.field.clone(), alias.clone());
                let body = conjunction(&block.member, fields, table, &nested, args)?;
                exists(&count.counted_scope(bindings), &alias, &body)
            }
            Filter::Leaf(leaf) => {
                let field = lookup(&leaf.field)?;
                if !bindings.is_empty() {
                    check_scope(field, bindings)?;
                    ensure!(
                        field.nullable || !matches!(leaf.op.as_str(), "missing" | "present"),
                        "member value cannot be missing"
                    );
                    field.predicate(leaf, &field.value_sql(bindings), args)?
                } else if field.via.is_empty()
                    && field.scopes.len() <= 1
                    && !(field.count && field.many)
                {
                    field.condition(leaf, table, args)?
                } else if field.many {
                    independent(field, leaf, args)?
                } else {
                    field.predicate(leaf, &field.scalar_sql(), args)?
                }
            }
        });
    }
    Ok(terms.join(" AND "))
}

// A flat multi-value condition implicitly opens a fresh chain of members.
// Missing for a required value means *no complete chain*, not a failed
// inner lookup on some member. Optional values need an actual NULL row.
fn independent(field: &Field, leaf: &LeafFilter, args: &mut Vec<Sql>) -> Result<String> {
    let bindings: Bindings = field
        .scopes()
        .into_iter()
        .enumerate()
        .map(|(i, key)| (key.to_owned(), format!("m{i}")))
        .collect();
    let absent = leaf.op == "missing" && !field.nullable;
    let mut sql = field.predicate(leaf, &field.value_sql(&bindings), args)?;
    if absent {
        // Still validate the unary predicate above (no value or end allowed).
        sql = "1".into();
    }
    for scope in field.members(&bindings).into_iter().rev() {
        sql = exists(&scope, &bindings[&scope.key], &sql);
    }
    Ok(if absent { format!("NOT {sql}") } else { sql })
}
