//! Structural validation only. Renderer IDs have no server-side meaning.
use crate::Select;
use anyhow::{bail, ensure, Result};
use serde::{de, Deserializer};
use serde_json::value::RawValue;
use std::collections::BTreeMap;

// Every object in the presentation grammar is nonempty. Keep children raw
// until we check the depth, and catch duplicate keys after JSON unescaping.
fn members(raw: &RawValue) -> Result<BTreeMap<String, &RawValue>> {
    struct Object;
    impl<'de> de::Visitor<'de> for Object {
        type Value = BTreeMap<String, &'de RawValue>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a nonempty presentation object")
        }
        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut members = BTreeMap::new();
            while let Some((key, value)) = map.next_entry()? {
                if members.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate presentation key"));
                }
            }
            if members.is_empty() {
                return Err(de::Error::custom("empty presentation object"));
            }
            Ok(members)
        }
    }
    Ok(serde_json::Deserializer::from_str(raw.get()).deserialize_map(Object)?)
}

pub(super) fn validate(view: &RawValue) -> Result<()> {
    let mut count = 0;
    for (root, value) in members(view)? {
        ensure!(
            matches!(root.as_str(), "record" | "group"),
            "invalid presentation root"
        );
        node(value, 0, &mut count)?;
    }
    Ok(())
}

fn node(raw: &RawValue, depth: usize, count: &mut usize) -> Result<()> {
    *count += 1;
    ensure!(depth <= 8 && *count <= 256, "presentation limit exceeded");
    for (key, value) in members(raw)? {
        match key.as_str() {
            "layout" if depth > 0 => {
                ensure!(
                    serde_json::from_str::<String>(value.get())? == "grid",
                    "invalid nested layout"
                );
            }
            "renderer" => {
                let id: String = serde_json::from_str(value.get())?;
                ensure!(
                    (1..=64).contains(&id.len())
                        && id.as_bytes()[0].is_ascii_lowercase()
                        && id
                            .bytes()
                            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-')),
                    "invalid renderer ID"
                );
            }
            "fields" => {
                for (alias, child) in members(value)? {
                    ensure!(
                        Select::valid_saved_alias(&alias),
                        "invalid presentation alias"
                    );
                    node(child, depth + 1, count)?;
                }
            }
            _ => bail!("invalid presentation key"),
        }
    }
    Ok(())
}
