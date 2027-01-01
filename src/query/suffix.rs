//! Exact suffixes on a single text value, including text with embedded NULs.
use super::{Connection, Filter, Query};
use anyhow::{ensure, Result};
use rusqlite::{functions::FunctionFlags, types::ValueRef};
use std::collections::BTreeSet;

pub(super) const OP: &str = "suffixAny";

pub(super) fn validate(text: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for part in text.split(',') {
        ensure!(seen.len() < 16, "too many suffixes");
        ensure!(
            (1..=128).contains(&part.len())
                && part.trim() == part
                && !part.chars().any(char::is_control),
            "invalid suffix"
        );
        ensure!(seen.insert(part), "duplicate suffix");
    }
    Ok(())
}

pub(super) fn used(filters: &[Filter]) -> bool {
    filters.iter().any(|filter| match filter {
        Filter::Leaf(leaf) => leaf.op == OP,
        Filter::Member(block) => used(&block.member),
    })
}

pub(super) fn register(db: &Connection, query: &Query) -> rusqlite::Result<()> {
    if !used(&query.filters) && !query.choices.as_ref().is_some_and(|c| used(&c.within)) {
        return Ok(());
    }
    // Bind one list per leaf and cache its split on the constant argument.
    // Read the column only once, without scanning or normalizing its prefix.
    db.create_scalar_function(
        "ykb_suffix_any",
        2,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_DIRECTONLY,
        |ctx| {
            let ValueRef::Text(bytes) = ctx.get_raw(0) else {
                return Ok(false);
            };
            let suffixes = ctx.get_or_create_aux(1, |value| {
                value
                    .as_str()
                    .map(|s| s.split(',').map(str::to_owned).collect::<Vec<_>>())
            })?;
            Ok(suffixes.iter().any(|s| bytes.ends_with(s.as_bytes())))
        },
    )
}
