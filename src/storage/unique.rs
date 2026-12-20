use super::Adapter;
use anyhow::{ensure, Context, Result};
use std::fmt::Write;
use stuffbase_schema::Schema;

fn quoted(name: String) -> Result<String> {
    ensure!(!name.contains('\0'), "invalid SQLite identifier");
    Ok(format!("\"{}\"", name.replace('"', "\"\"")))
}

// Schema::check guarantees that every key targets exactly one relation.
// Do not include owner_id, position or path: member keys are global.
pub(super) fn emit(schema: &Schema, a: &dyn Adapter, out: &mut String) -> Result<()> {
    for (i, &key) in schema.unique.iter().enumerate() {
        let (root, first) = key
            .first()
            .and_then(|p| p.split_once('.'))
            .context("invalid unique key")?;
        let table = quoted(match first.rsplit_once("[]") {
            Some((collection, _)) => a.child(root, collection),
            None => a.table(root),
        })?;
        let mut columns = Vec::new();
        for path in key {
            let (_, field) = path.split_once('.').context("invalid unique field")?;
            columns.push(quoted(a.column(field))?);
        }
        writeln!(
            out,
            "CREATE UNIQUE INDEX sb_unique_{i} ON {table} ({});",
            columns.join(", ")
        )?;
    }
    Ok(())
}
