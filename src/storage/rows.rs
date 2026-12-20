//! The caller owns the transaction, validation, and the entities row.
use super::{Adapter, Body, Collection, Node, Plan, Standard};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params_from_iter, types::Value as Sql, Connection, Row};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use stuffbase_schema::{List, Schema, Shape};

/// Write canonical entity data (not a type/data envelope). The caller must
/// supply the entities row and roll back the transaction on any error.
/// Replacement rewrites all materialized relations, not just supplied keys.
pub fn write(
    db: &Connection,
    schema: &Schema,
    id: i64,
    kind: &str,
    data: &Value,
    replacing: bool,
) -> Result<()> {
    write_with(db, schema, id, kind, data, replacing, &Standard)
}
pub fn write_with(
    db: &Connection,
    schema: &Schema,
    id: i64,
    kind: &str,
    data: &Value,
    replacing: bool,
    a: &dyn Adapter,
) -> Result<()> {
    Owner { db, schema, id, a }.write(kind, data, replacing)
}
/// Read entity data including nested parent objects, using decimal-string
/// links and the same dense or positioned list encoding as `stuffbase_schema`.
pub fn read(db: &Connection, schema: &Schema, id: i64, kind: &str) -> Result<Value> {
    read_with(db, schema, id, kind, &Standard)
}
pub fn read_with(
    db: &Connection,
    schema: &Schema,
    id: i64,
    kind: &str,
    a: &dyn Adapter,
) -> Result<Value> {
    Owner { db, schema, id, a }.read(kind)
}

#[derive(Default)]
struct Bindings<'a> {
    columns: Vec<&'a str>,
    params: Vec<Sql>,
}
impl<'a> Bindings<'a> {
    fn bind(&mut self, name: &'a str, value: Sql) {
        self.columns.push(name);
        self.params.push(value);
    }
    fn insert(self, db: &Connection, table: &str) -> Result<()> {
        let names = self.columns.join(",");
        let slots = vec!["?"; self.params.len()].join(",");
        db.prepare_cached(&format!("INSERT INTO {table} ({names}) VALUES ({slots})"))?
            .execute(params_from_iter(self.params))
            .with_context(|| format!("insert {table}"))?;
        Ok(())
    }
    fn update(mut self, db: &Connection, table: &str, owner: i64) -> Result<()> {
        if self.columns.is_empty() {
            return Ok(());
        }
        let assignments = self
            .columns
            .iter()
            .map(|name| format!("{name}=?"))
            .collect::<Vec<_>>()
            .join(",");
        self.params.push(Sql::Integer(owner));
        let sql = format!("UPDATE {table} SET {assignments} WHERE id=?");
        ensure!(
            db.prepare_cached(&sql)?
                .execute(params_from_iter(self.params))?
                == 1,
            "missing {table} row"
        );
        Ok(())
    }
}

struct Owner<'a> {
    db: &'a Connection,
    schema: &'a Schema,
    id: i64,
    a: &'a dyn Adapter,
}

impl Owner<'_> {
    fn plan(&self, kind: &str) -> Result<Plan> {
        Ok(Plan::new(
            self.schema,
            self.a,
            self.schema.get(kind).context("unknown declaration")?,
        ))
    }
    fn write(&self, kind: &str, data: &Value, replacing: bool) -> Result<()> {
        let plan = self.plan(kind)?;
        let mut row = Bindings::default();
        if !replacing {
            row.bind("id", Sql::Integer(self.id));
        }
        for (name, node) in &plan.fields {
            if replacing {
                self.clear(node)?;
            }
            if let Body::Parent(parent) = node.body {
                self.write(parent, &data[*name], replacing)?;
            } else {
                self.put(node, &data[*name], &mut row, None)
                    .context(*name)?;
            }
        }
        if replacing {
            row.update(self.db, &plan.table, self.id)
        } else {
            row.insert(self.db, &plan.table)
        }
    }
    // Clear by owner exactly once per relation, even when its new parent
    // is absent. Never clear deferred collections on a partial update.
    fn clear(&self, node: &Node) -> Result<()> {
        match &node.body {
            Body::Collection(c) if !c.deferred => {
                self.clear(&c.item)?;
                self.db
                    .prepare_cached(&format!("DELETE FROM {} WHERE owner_id=?", c.table))?
                    .execute([self.id])?;
            }
            Body::Object(fields) => {
                for (_, part) in fields {
                    self.clear(part)?;
                }
            }
            _ => (),
        }
        Ok(())
    }
    fn put<'a>(
        &self,
        node: &'a Node,
        data: &Value,
        row: &mut Bindings<'a>,
        path: Option<&str>,
    ) -> Result<()> {
        if let Some(bit) = &node.presence {
            row.bind(bit, Sql::Integer(i64::from(!data.is_null())));
        }
        match &node.body {
            Body::Parent(_) => unreachable!(),
            Body::Scalar { column, shape } => {
                let value = if data.is_null() {
                    Sql::Null
                } else {
                    encode(self.a, *shape, data)?
                };
                row.bind(column, value);
            }
            Body::Object(fields) => {
                for (name, part) in fields {
                    self.put(part, &data[*name], row, path)?;
                }
            }
            Body::Collection(c) if c.deferred => ensure!(
                data == &json!({"deferred":true}),
                "expected membership delta to be separated first"
            ),
            Body::Collection(c) if !data.is_null() => {
                if let Some(items) = data.as_array() {
                    for (i, value) in items.iter().enumerate() {
                        self.item(c, path, i.try_into()?, value)?;
                    }
                } else {
                    ensure!(!c.set, "expected set array");
                    let list: List<Value> = List::deserialize(data)?;
                    for (position, value) in list.positioned() {
                        self.item(c, path, position, value)?;
                    }
                }
            }
            Body::Collection(_) => (),
        }
        Ok(())
    }
    fn item(
        &self,
        c: &Collection,
        parent: Option<&str>,
        position: i64,
        data: &Value,
    ) -> Result<()> {
        let mut row = Bindings::default();
        row.bind("owner_id", Sql::Integer(self.id));
        let flat = self.a.flat_collections();
        let path = if flat {
            None
        } else {
            // The tuple of ancestor positions identifies one member, even if
            // its siblings have the same value or its positions are sparse.
            if let Some(parent) = parent {
                row.bind("parent_path", Sql::Text(parent.into()));
            }
            let path = format!("{}/{position}", parent.unwrap_or_default());
            row.bind("path", Sql::Text(path.clone()));
            Some(path)
        };
        if !flat || !c.set {
            row.bind("position", Sql::Integer(position));
        }
        self.put(&c.item, data, &mut row, path.as_deref())?;
        row.insert(self.db, &c.table)
    }
    fn read(&self, kind: &str) -> Result<Value> {
        let plan = self.plan(kind)?;
        let sql = format!("SELECT * FROM {} WHERE id=?", plan.table);
        let mut stmt = self.db.prepare_cached(&sql)?;
        let mut rows = stmt.query([self.id])?;
        let row = rows
            .next()?
            .with_context(|| format!("missing {kind} row #{}", self.id))?;
        self.object(&plan.fields, row, None)
    }
    fn object(&self, fields: &[(&str, Node)], row: &Row<'_>, path: Option<&str>) -> Result<Value> {
        let mut map = Map::new();
        for (name, part) in fields {
            map.insert(
                (*name).into(),
                self.get(part, row, path)
                    .with_context(|| part.path.clone())?,
            );
        }
        Ok(Value::Object(map))
    }
    fn get(&self, node: &Node, row: &Row<'_>, path: Option<&str>) -> Result<Value> {
        if let Some(bit) = &node.presence {
            if !row.get::<_, bool>(bit.as_str())? {
                return Ok(Value::Null);
            }
        }
        match &node.body {
            Body::Parent(kind) => self.read(kind),
            Body::Object(fields) => self.object(fields, row, path),
            Body::Scalar { column, shape } => {
                let value: Sql = row.get(column.as_str())?;
                if value == Sql::Null && node.optional {
                    return Ok(Value::Null);
                }
                decode(self.a, *shape, value)
            }
            Body::Collection(c) if c.deferred => Ok(json!({"deferred": true})),
            Body::Collection(c) => self.items(c, path),
        }
    }
    fn items(&self, c: &Collection, parent: Option<&str>) -> Result<Value> {
        let flat = self.a.flat_collections();
        let condition = if parent.is_some() {
            " AND parent_path=?"
        } else {
            ""
        };
        let order = if flat && c.set {
            ""
        } else {
            " ORDER BY position"
        };
        let sql = format!(
            "SELECT * FROM {} WHERE owner_id=?{condition}{order}",
            c.table
        );
        let mut stmt = self.db.prepare_cached(&sql)?;
        let mut rows = if let Some(path) = parent {
            stmt.query((self.id, path))?
        } else {
            stmt.query([self.id])?
        };
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            let path: Option<String> = if flat { None } else { Some(row.get("path")?) };
            let position = if c.set { 0 } else { row.get("position")? };
            entries.push((position, self.get(&c.item, row, path.as_deref())?));
        }
        if c.set || entries.iter().map(|e| e.0).eq((0..).take(entries.len())) {
            Ok(Value::Array(
                entries.into_iter().map(|(_, value)| value).collect(),
            ))
        } else {
            Ok(serde_json::to_value(
                List::from_positioned(entries).map_err(anyhow::Error::msg)?,
            )?)
        }
    }
}

fn encode(a: &dyn Adapter, shape: Shape, value: &Value) -> Result<Sql> {
    if let Some(custom) = a.encode(shape, value) {
        return custom;
    }
    Ok(match (shape, shape.base_atom()) {
        (Shape::Link(_), _) => {
            let text = value.as_str().context("unresolved link")?;
            let id: i64 = text.parse().context("unresolved link")?;
            ensure!(id > 0 && text == id.to_string(), "invalid stored id");
            Sql::Integer(id)
        }
        (_, Some("UInt")) => Sql::Integer(value.as_u64().context("expected UInt")?.try_into()?),
        (_, Some("Bool")) => Sql::Integer(value.as_bool().context("expected Bool")?.into()),
        (_, Some("Blob")) => Sql::Blob(hex::decode(crate::validate::blob_hex(value)?)?),
        (_, Some("Text" | "Token" | "DateTime")) => {
            Sql::Text(value.as_str().context("expected text")?.into())
        }
        _ => bail!("unsupported scalar {shape}"),
    })
}
fn decode(a: &dyn Adapter, shape: Shape, value: Sql) -> Result<Value> {
    if let Some(custom) = a.decode(shape, &value) {
        return custom;
    }
    Ok(match (shape, shape.base_atom(), value) {
        (Shape::Link(_), _, Sql::Integer(id)) if id > 0 => Value::String(id.to_string()),
        (_, Some("UInt"), Sql::Integer(n)) if n >= 0 => Value::from(n),
        (_, Some("Bool"), Sql::Integer(n @ 0..=1)) => Value::Bool(n == 1),
        (_, Some("Blob"), Sql::Blob(bytes)) => Value::String(hex::encode(bytes)),
        (_, Some("Text" | "Token" | "DateTime"), Sql::Text(s)) => Value::String(s),
        _ => bail!("invalid stored {shape}"),
    })
}
