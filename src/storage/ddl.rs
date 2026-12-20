use super::{Adapter, Body, Collection, Node, Plan, Standard};
use anyhow::{bail, ensure, Result};
use std::{collections::HashSet, fmt::Write};
use stuffbase_schema::{Definition, Kind, Schema, Shape};

pub const DEFER: &str = "DEFERRABLE INITIALLY DEFERRED";

pub fn ddl(schema: &Schema) -> Result<String> {
    let root = "CREATE TABLE entities (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL) STRICT;\n";
    Ok(format!("{root}{}", ddl_with(schema, &Standard)?))
}

/// Emit declaration tables and the reverse-link view. Caller supplies entities.
pub fn ddl_with(schema: &Schema, a: &dyn Adapter) -> Result<String> {
    schema.check().map_err(anyhow::Error::msg)?;
    let mut out = String::new();
    let mut emitted = HashSet::new();
    for d in schema.definitions.iter().filter(|d| d.kind == Kind::Entity) {
        emit(schema, a, d, &mut emitted, &mut out)?;
    }
    let mut edges = Vec::new();
    for d in schema.definitions.iter().filter(|d| d.kind != Kind::Value) {
        // A link may also target an abstract class without concrete children.
        emit(schema, a, d, &mut emitted, &mut out)?;
        let plan = Plan::new(schema, a, d);
        for (_, node) in plan.fields {
            references(&node, &plan.table, "id", &mut edges);
        }
    }
    super::unique::emit(schema, a, &mut out)?;
    if edges.is_empty() {
        edges.push("SELECT id, id FROM entities WHERE 0".into());
    }
    writeln!(
        out,
        "CREATE VIEW refs(owner_id, target_id) AS\n{};",
        edges.join("\nUNION ALL\n")
    )?;
    Ok(out)
}

fn emit(
    schema: &Schema,
    a: &dyn Adapter,
    def: &Definition,
    emitted: &mut HashSet<&'static str>,
    out: &mut String,
) -> Result<()> {
    if !emitted.insert(def.name) {
        return Ok(());
    }
    let plan = Plan::new(schema, a, def);
    let mut parent = "entities".to_owned();
    let mut cols = Vec::new();
    let mut children = String::new();
    for (_, node) in plan.fields {
        if let Body::Parent(name) = node.body {
            emit(
                schema,
                a,
                schema.get(name).expect("checked schema"),
                emitted,
                out,
            )?;
            parent = a.table(name);
        } else {
            columns(a, &node, false, &mut cols, &plan.table, None, &mut children)?;
        }
    }
    cols.insert(0, format!("id INTEGER PRIMARY KEY REFERENCES {parent}(id)"));
    a.constraints(def.name, &mut cols);
    writeln!(
        out,
        "CREATE TABLE {} (\n  {}\n) STRICT;",
        plan.table,
        cols.join(",\n  ")
    )?;
    out.push_str(&children);
    Ok(())
}

fn columns(
    a: &dyn Adapter,
    node: &Node,
    nullable: bool,
    cols: &mut Vec<String>,
    owner: &str,
    parent: Option<&str>,
    children: &mut String,
) -> Result<()> {
    if let Some(bit) = &node.presence {
        cols.push(format!("{bit} INTEGER NOT NULL CHECK ({bit} IN (0,1))"));
    }
    let nullable = nullable || node.optional;
    match &node.body {
        Body::Parent(_) => unreachable!(),
        Body::Scalar { column, shape } => {
            let suffix = if nullable { "" } else { " NOT NULL" };
            let spec = match (a.scalar_sql(*shape, suffix), shape, shape.base_atom()) {
                (Some(spec), _, _) => spec,
                (_, Shape::Link(kind), _) => {
                    format!("INTEGER{suffix} REFERENCES {}(id) {DEFER}", a.table(kind))
                }
                (_, _, Some("Token")) => {
                    format!("TEXT{suffix} CHECK ({column} <> '' AND trim({column}) = {column})")
                }
                (_, _, Some("UInt")) => format!("INTEGER{suffix} CHECK ({column} >= 0)"),
                (_, _, Some("Bool")) => format!("INTEGER{suffix} CHECK ({column} IN (0,1))"),
                (_, _, Some("Text" | "DateTime")) => format!("TEXT{suffix}"),
                (_, _, Some("Blob")) => format!("BLOB{suffix}"),
                _ => bail!("unsupported SQLite scalar: {shape}"),
            };
            cols.push(format!("{column} {spec}"));
        }
        Body::Object(fields) => {
            for (_, part) in fields {
                columns(a, part, nullable, cols, owner, parent, children)?;
            }
        }
        Body::Collection(c) => collection(a, c, owner, parent, children)?,
    }
    Ok(())
}

fn collection(
    a: &dyn Adapter,
    c: &Collection,
    owner: &str,
    parent: Option<&str>,
    out: &mut String,
) -> Result<()> {
    let mut cols = vec![format!(
        "owner_id INTEGER NOT NULL REFERENCES {owner}(id) {DEFER}"
    )];
    let mut key = vec!["owner_id"];
    let flat = a.flat_collections();
    if !flat {
        if parent.is_some() {
            cols.push("parent_path TEXT NOT NULL".into());
            key.push("parent_path");
        }
        cols.push("path TEXT NOT NULL".into());
    } else {
        ensure!(parent.is_none(), "flat layout cannot nest collections");
    }
    if !flat || !c.set {
        cols.push("position INTEGER NOT NULL".into());
        key.push("position");
    } else {
        ensure!(!c.item.optional, "flat set requires non-null keys");
        match &c.item.body {
            Body::Scalar { column, .. } => key.push(column),
            Body::Object(fields) => {
                for (_, part) in fields {
                    ensure!(!part.optional, "flat set requires non-null keys");
                    let Body::Scalar { column, .. } = &part.body else {
                        bail!("expected flat set key")
                    };
                    key.push(column);
                }
            }
            _ => bail!("expected flat set key"),
        }
    }
    let mut children = String::new();
    columns(
        a,
        &c.item,
        false,
        &mut cols,
        owner,
        Some(&c.table),
        &mut children,
    )?;
    cols.push(format!("PRIMARY KEY ({})", key.join(", ")));
    if !flat {
        cols.push("UNIQUE (owner_id, path)".into());
    }
    if let Some(parent) = parent {
        cols.push(format!(
            "FOREIGN KEY (owner_id, parent_path) REFERENCES {parent}(owner_id, path) {DEFER}"
        ));
    }
    writeln!(
        out,
        "CREATE TABLE {} (\n  {}\n) STRICT;",
        c.table,
        cols.join(",\n  ")
    )?;
    out.push_str(&children);
    Ok(())
}

fn references(node: &Node, table: &str, owner: &str, edges: &mut Vec<String>) {
    match &node.body {
        Body::Scalar {
            column,
            shape: Shape::Link(_),
        } => edges.push(format!(
            "SELECT {owner}, {column} FROM {table} WHERE {column} IS NOT NULL"
        )),
        Body::Object(fields) => {
            for (_, part) in fields {
                references(part, table, owner, edges);
            }
        }
        Body::Collection(c) => references(&c.item, &c.table, "owner_id", edges),
        _ => (),
    }
}
