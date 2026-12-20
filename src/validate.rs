//! Validate the wire representation, not just SQLite's column affinities. In
//! particular, recursively canonicalize unordered sets *before* testing equality.
use crate::schema::{Kind, Schema, Shape, Token};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(crate) fn decimal(s: &str) -> Result<i64> {
    let n = s.parse::<i64>().context("expected an i64 decimal string")?;
    ensure!(s == n.to_string(), "noncanonical decimal");
    Ok(n)
}

pub(crate) fn blob_hex(value: &Value) -> Result<&str> {
    let text = value.as_str().context("expected Blob string")?;
    ensure!(
        text.len().is_multiple_of(2)
            && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "expected even-length lowercase hex for Blob"
    );
    Ok(text)
}

pub(crate) fn entity(schema: &Schema, name: &str, data: &Value) -> Result<Value> {
    ensure!(
        schema.get(name).is_some_and(|d| d.kind == Kind::Entity),
        "not a concrete type: {name}"
    );
    object(schema, name, data).with_context(|| name.to_owned())
}

fn object(schema: &Schema, name: &str, data: &Value) -> Result<Value> {
    let def = schema.get(name).context("unknown object type")?;
    let input = data.as_object().context("expected an object")?;
    for key in input.keys() {
        ensure!(
            def.fields.iter().any(|f| f.name == key),
            "unknown field: {key}"
        );
    }
    let mut result = serde_json::Map::new();
    for field in def.fields {
        let value = input.get(field.name).unwrap_or(&Value::Null);
        let checked = normalize(schema, field.shape, value).context(field.name)?;
        result.insert(field.name.to_owned(), checked);
    }
    Ok(Value::Object(result))
}

fn normalize(schema: &Schema, shape: Shape, value: &Value) -> Result<Value> {
    match shape {
        Shape::Parent(name) | Shape::Object(name) => return object(schema, name, value),
        Shape::Option(t) if !value.is_null() => return normalize(schema, *t, value),
        Shape::Option(_) => (),
        Shape::Link(_) => {
            // The deferred foreign key to the declared type's table checks
            // existence and subtype compatibility at transaction commit.
            let id = decimal(value.as_str().context("expected link ID string")?)?;
            ensure!(id > 0, "expected a positive ID");
        }
        Shape::Atom(atom) | Shape::Named(_, atom) => match atom {
            "Text" => ensure!(value.is_string(), "expected Text"),
            "Blob" => {
                blob_hex(value)?;
            }
            "UInt" => ensure!(
                value.as_i64().is_some_and(|x| x >= 0),
                "expected UInt through i64::MAX"
            ),
            "Bool" => ensure!(value.is_boolean(), "expected Bool"),
            "Token" => {
                Token::new(value.as_str().context("expected Token")?)
                    .map_err(anyhow::Error::msg)?;
            }
            "DateTime" => ensure!(
                value.as_str().is_some_and(crate::date_time),
                "invalid DateTime"
            ),
            _ => bail!("unknown scalar: {atom}"),
        },
        Shape::List(inner) if value.is_object() => {
            let entries = value["positioned"]
                .as_array()
                .context("expected positioned list")?;
            ensure!(
                value.as_object().unwrap().len() == 1,
                "unexpected list keys"
            );
            let mut ordered = BTreeMap::new();
            for entry in entries {
                let pos = decimal(
                    entry["position"]
                        .as_str()
                        .context("expected list position")?,
                )?;
                let item = entry.get("value").context("missing list value")?;
                ensure!(
                    entry.as_object().unwrap().len() == 2,
                    "unexpected entry keys"
                );
                let item = normalize(schema, *inner, item).with_context(|| format!("[{pos}]"))?;
                ensure!(
                    ordered.insert(pos, item).is_none(),
                    "duplicate list position"
                );
            }
            if ordered.keys().copied().eq((0..).take(ordered.len())) {
                return Ok(Value::Array(ordered.into_values().collect()));
            }
            let entries: Vec<_> = ordered
                .into_iter()
                .map(|(p, v)| json!({"position":p.to_string(),"value":v}))
                .collect();
            return Ok(json!({"positioned":entries}));
        }
        Shape::List(inner) | Shape::Set(inner) => {
            let array = value.as_array().context("expected an array")?;
            let mut checked = array
                .iter()
                .enumerate()
                .map(|(i, v)| normalize(schema, *inner, v).with_context(|| format!("[{i}]")))
                .collect::<Result<Vec<_>>>()?;
            if matches!(shape, Shape::Set(_)) {
                checked.sort_by_cached_key(Value::to_string);
                ensure!(
                    !checked.windows(2).any(|w| w[0] == w[1]),
                    "duplicate set member"
                );
            }
            return Ok(Value::Array(checked));
        }
    }
    Ok(value.clone())
}
