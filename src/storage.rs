//! Relational mapping for a checked Schema. Each declaration owns a table;
//! embedded values share its row, and each collection has a separate relation.
//! DDL, field discovery and both directions of IO use this same plan.
//!
//! These are low-level primitives for applications that manage their own
//! transaction and entities table. Use [`crate::Database`] for validation,
//! set normalization, identity allocation and schema checks. Row operations
//! assume the same checked schema and adapter that created the tables.
mod ddl;
mod rows;
#[cfg(test)]
mod tests;
mod unique;

pub use ddl::{ddl, ddl_with, DEFER};
pub use rows::{read, read_with, write, write_with};

use crate::query::{add_field, Field};
use anyhow::Result;
use rusqlite::types::Value as Sql;
use serde_json::Value;
use stuffbase_schema::{Definition, Schema, Shape};

// Prefix + byte encoding avoids reserved words, SQLite's case folding, and
// collisions with internal names (id, position, owner_id, ...).
fn identifier(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

/// A trusted application can customize SQL names, scalar codecs and constraints.
/// Name overrides must return safe bare SQLite identifiers, never user input.
pub trait Adapter {
    fn table(&self, kind: &str) -> String {
        format!("e_{}", identifier(kind))
    }
    fn child(&self, kind: &str, field: &str) -> String {
        format!("c_{}_{}", identifier(kind), identifier(field))
    }
    fn column(&self, field: &str) -> String {
        format!("f_{}", identifier(field))
    }
    /// Flat relations omit path keys and use their scalar columns as set keys.
    fn flat_collections(&self) -> bool {
        false
    }
    fn deferred(&self, _kind: &str, _field: &str) -> bool {
        false
    }
    fn constraints(&self, _kind: &str, _cols: &mut Vec<String>) {}
    fn scalar_sql(&self, _shape: Shape, _suffix: &str) -> Option<String> {
        None
    }
    fn encode(&self, _shape: Shape, _value: &Value) -> Option<Result<Sql>> {
        None
    }
    fn decode(&self, _shape: Shape, _value: &Sql) -> Option<Result<Value>> {
        None
    }
    fn queryable(&self, _shape: Shape) -> bool {
        true
    }
    /// Append this declaration's own query fields, expanding embedded values
    /// but not parents (which retain their own declaration and field names).
    fn query_fields(&self, schema: &Schema, def: &Definition, out: &mut Vec<Field>) {
        let plan = Plan::new(schema, self, def);
        for (_, field) in plan.fields {
            field.query(self, out, def.name, &plan.table, None, &[]);
        }
    }
}

pub struct Standard;
impl Adapter for Standard {}

struct Plan {
    table: String,
    fields: Vec<(&'static str, Node)>,
}

struct Node {
    path: String,
    optional: bool,
    // SQL NULL suffices for scalars. Containers need an explicit bit to
    // distinguish None, Some([]), and Some({ all fields absent }).
    presence: Option<String>,
    body: Body,
}

enum Body {
    Parent(&'static str),
    Scalar { column: String, shape: Shape },
    Object(Vec<(&'static str, Node)>),
    Collection(Collection),
}

struct Collection {
    table: String,
    set: bool,
    deferred: bool,
    item: Box<Node>,
}

impl Plan {
    fn new(schema: &Schema, adapter: &(impl Adapter + ?Sized), def: &Definition) -> Self {
        let fields = def
            .fields
            .iter()
            .map(|f| {
                (
                    f.name,
                    Node::new(schema, adapter, def.name, f.name.to_owned(), f.shape),
                )
            })
            .collect();
        Self {
            table: adapter.table(def.name),
            fields,
        }
    }
}

impl Node {
    fn new(
        schema: &Schema,
        a: &(impl Adapter + ?Sized),
        kind: &str,
        path: String,
        mut shape: Shape,
    ) -> Self {
        let optional = matches!(shape, Shape::Option(_));
        if let Shape::Option(t) = shape {
            shape = *t;
        }
        let body = match shape {
            Shape::Parent(name) => Body::Parent(name),
            Shape::Object(name) => Body::Object(
                schema
                    .get(name)
                    .expect("checked schema")
                    .fields
                    .iter()
                    .map(|f| {
                        (
                            f.name,
                            Self::new(schema, a, kind, format!("{path}.{}", f.name), f.shape),
                        )
                    })
                    .collect(),
            ),
            Shape::List(inner) | Shape::Set(inner) => Body::Collection(Collection {
                table: a.child(kind, &path),
                set: matches!(shape, Shape::Set(_)),
                deferred: a.deferred(kind, &path),
                item: Box::new(Self::new(schema, a, kind, format!("{path}[]"), *inner)),
            }),
            _ => Body::Scalar {
                column: a.column(&path),
                shape,
            },
        };
        let presence = (optional && matches!(body, Body::Object(_) | Body::Collection(_)))
            .then(|| format!("p_{}", identifier(&path)));
        Self {
            path,
            optional,
            presence,
            body,
        }
    }

    fn query(
        &self,
        a: &(impl Adapter + ?Sized),
        out: &mut Vec<Field>,
        kind: &str,
        table: &str,
        collection: Option<&str>,
        bits: &[String],
    ) {
        let nullable = !bits.is_empty() || self.optional;
        let mut bits = bits.to_vec();
        bits.extend(self.presence.iter().cloned());
        match &self.body {
            Body::Parent(_) => (), // The query compiler handles inherited fields.
            Body::Scalar { column, shape } => {
                if a.queryable(*shape) {
                    let path = self.path.strip_suffix("[]").unwrap_or(&self.path);
                    add_field(
                        out,
                        format!("{kind}.{path}"),
                        *shape,
                        table,
                        column,
                        collection,
                        nullable,
                    );
                }
            }
            Body::Object(fields) => {
                for (_, node) in fields {
                    node.query(a, out, kind, table, collection, &bits);
                }
            }
            Body::Collection(c) => {
                let key = format!("{kind}.{}", self.path);
                c.item.query(a, out, kind, &c.table, Some(&key), &[]);
                add_field(
                    out,
                    format!("{key}.count"),
                    Shape::Atom("UInt"),
                    &c.table,
                    "",
                    collection,
                    nullable,
                );
                if nullable {
                    out.last_mut().unwrap().require_presence(table, &bits);
                }
            }
        }
    }
}
