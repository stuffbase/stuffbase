//! Read-only library browsing scopes (search and bounded ID lists) without
//! synthetic classes, persistent indexes, temp tables, or dynamic identifiers.
use super::*;

const MAX_IDS: usize = 500;
const MAX_SEARCH: usize = 256;

pub(super) fn model() -> Value {
    json!({"maxIds": MAX_IDS, "maxSearch": MAX_SEARCH})
}

pub(super) fn root(adapter: &dyn Adapter, class: &str) -> Result<(String, Vec<Field>)> {
    let def = adapter
        .schema()
        .get(class)
        .filter(|d| d.kind != Kind::Value)
        .context("invalid class")?;
    Ok((adapter.table(def.name), fields(adapter, def)))
}

pub(super) fn flag<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(d).map(Some)
}

// Check the wire length before deduplication. Stop at the first excess ID
// rather than allocating an unbounded Vec<String> for a malformed request.
pub(super) fn ids<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<i64>>, D::Error> {
    struct Ids;
    impl<'de> de::Visitor<'de> for Ids {
        type Value = Vec<i64>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an array of decimal ID strings")
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<i64>, A::Error> {
            let mut seen = BTreeSet::new();
            let mut ids = Vec::new();
            let mut n = 0;
            while let Some(s) = seq.next_element::<String>()? {
                n += 1;
                if n > MAX_IDS || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(de::Error::custom("invalid ID list"));
                }
                let id = s.parse::<i64>().map_err(de::Error::custom)?;
                if seen.insert(id) {
                    ids.push(id);
                }
            }
            Ok(ids)
        }
    }
    d.deserialize_seq(Ids).map(Some)
}

impl Query {
    pub(super) fn scope(
        &self,
        adapter: &dyn Adapter,
        table: &str,
        fields: &[Field],
    ) -> Result<(String, Vec<Sql>)> {
        let mut args = Vec::new();
        // The bounded JSON array is generated from checked i64s. json_each
        // preserves integer precision and exposes the original ordinal as key.
        let mut from = if let Some(ids) = &self.ids {
            args.push(Sql::Text(serde_json::to_string(ids)?));
            format!("FROM json_each(?) shelf CROSS JOIN {table} c ON c.id=shelf.value")
        } else {
            format!("FROM {table} c")
        };
        let mut terms = vec![];
        if let Some(text) = &self.search {
            ensure!(
                !text.trim().is_empty() && text.chars().count() <= MAX_SEARCH,
                "invalid search"
            );
            if let Some(id) = text
                .strip_prefix('#')
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            {
                terms.push("c.id = ?".into());
                args.push(Sql::Integer(id.parse().unwrap_or(0)));
            } else {
                args.push(Sql::Text(text.to_ascii_lowercase()));
                terms.push(adapter.search_sql(&self.class, fields, args.len()));
            }
        }
        if !self.filters.is_empty() {
            terms.push(predicate::compile(&self.filters, fields, table, &mut args)?);
        }
        if !terms.is_empty() {
            from += " WHERE ";
            from += &terms.join(" AND ");
        }
        Ok((from, args))
    }
}
