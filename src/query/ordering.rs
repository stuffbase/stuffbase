//! Presentation order only. Equality, filtering and cluster boundaries keep
//! using the exact storage values, not these collations.
use super::{cluster, Connection, Field, Query, Result};
use icu_collator::{
    preferences::{CollationNumericOrdering, CollationType},
    Collator, CollatorBorrowed, CollatorPreferences,
};
use icu_locale_core::locale;
use rusqlite::functions::FunctionFlags;
use std::{cmp::Ordering, sync::LazyLock};

pub(super) fn text(a: &str, b: &str) -> Ordering {
    static PINYIN: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| {
        let mut prefs = CollatorPreferences::from(locale!("zh"));
        prefs.collation_type = Some(CollationType::Pinyin);
        prefs.numeric_ordering = Some(CollationNumericOrdering::True);
        Collator::try_new(prefs, Default::default()).expect("compiled Chinese collation")
    });
    PINYIN.compare(a, b)
}

fn date_key(s: &str, desc: bool) -> Option<(u8, i64, &str)> {
    // Keep calendar dates ahead of yearless dates and standalone clocks in both
    // ascending and descending order. Trailing zeros don't affect the value of
    // decimal fractions; comparing the remaining digits retains precision.
    let kind = if s.starts_with("--") {
        if desc {
            2
        } else {
            1
        }
    } else if s.as_bytes().get(2) == Some(&b':') {
        if desc {
            1
        } else {
            2
        }
    } else if desc {
        3
    } else {
        0
    };
    let (seconds, fraction) = cluster::timestamp(s).ok()?;
    Some((kind, seconds, fraction.trim_end_matches('0')))
}

pub(super) fn date(a: &str, b: &str, desc: bool) -> Ordering {
    date_key(a, desc).cmp(&date_key(b, desc))
}

// SQLite evaluates a sort key once per row. A collation would parse both
// dates again for every comparison, especially costly on deep pages.
fn register_date_key(db: &Connection) -> rusqlite::Result<()> {
    db.create_scalar_function(
        "ykb_date_key",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let Some(text) = ctx.get_raw(0).as_str_or_null()? else {
                return Ok(None);
            };
            let (kind, seconds, fraction) = date_key(text, ctx.get(1)?)
                .ok_or_else(|| rusqlite::Error::UserFunctionError("invalid DateTime".into()))?;
            // Sign-bit flip makes big-endian byte order match signed chronology.
            let mut bytes = Vec::with_capacity(9 + fraction.len());
            bytes.push(kind);
            bytes.extend((seconds ^ i64::MIN).to_be_bytes());
            bytes.extend(fraction.as_bytes());
            Ok(Some(bytes))
        },
    )
}

pub(super) fn record_order(db: &Connection, fields: &[Field], query: &Query) -> Result<String> {
    if query.sort.is_empty() && query.ids.is_some() {
        return Ok("shelf.key".into());
    }
    let mut order = String::new();
    for rule in &query.sort {
        // A terminal group falls back to records: skip group size and
        // collection members, but retain the other validated priorities.
        let Some(f) = fields.iter().find(|f| f.key == rule.field && f.sortable) else {
            continue;
        };
        match f.kind {
            "UInt" => order.push_str(&f.scalar_sql()),
            "DateTime" => {
                register_date_key(db)?;
                order.push_str(&format!(
                    "ykb_date_key({}, {})",
                    f.scalar_sql(),
                    u8::from(rule.dir == "desc")
                ));
            }
            _ => {
                db.create_collation("ykb_text", text)?;
                order.push_str(&f.scalar_sql());
                order.push_str(" COLLATE ykb_text");
            }
        }
        order.push_str(if rule.dir == "desc" { " DESC" } else { " ASC" });
        order.push_str(" NULLS LAST, ");
    }
    order.push_str("c.id");
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinyin_and_numeric_collation() {
        assert!(text("阿", "八").is_lt());
        assert!(text("剧场2", "剧场10").is_lt());
    }

    #[test]
    fn dates_compare_as_instants_without_losing_precision_or_shape() {
        assert!(date("2024", "23:59", true).is_gt());
        assert!(date("2024", "--02-29", true).is_gt());
        let date = |a, b| super::date(a, b, false);
        assert!(date("2024-01-01T01:00+08:00", "2023-12-31T18:00Z").is_lt());
        assert!(date("2024-01", "2024-01-01T00:00").is_eq());
        assert!(date("23:00:00.250+01:00", "22:00:00.25Z").is_eq());
        assert!(date("01:00:00.0000000000000000000000001", "01:00").is_gt());
        assert!(date("2024", "--02-29").is_lt());
        assert!(date("--02-29", "00:00").is_lt());
    }
}
