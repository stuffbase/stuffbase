use serde_json::json;
use stuffbase::{prelude::*, schema::Schema};

fields! {
    pub static MODEL;
    unique("Base.entries[].namespace", "Base.entries[].key");
    unique("Other.code");
    unique("Other.group", "Other.detail.key");
    unique("Other.labels[][]");
    Entry: Value { namespace: Token, key: Text }
    Base: Abstract { entries: Set<Entry> }
    First: Entity { base: Parent<Base> }
    Second: Entity { base: Parent<Base> }
    Other: Entity { code: Option<Token>, group: Text, detail: Entry, labels: List<List<Text>> }
}

fn conflict(error: anyhow::Error) {
    assert_eq!(
        error
            .downcast_ref::<rusqlite::Error>()
            .unwrap()
            .sqlite_error()
            .unwrap()
            .extended_code,
        rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    );
}

#[test]
fn abstract_member_keys_span_owners_and_subtypes() -> anyhow::Result<()> {
    let mut db = Database::memory(&MODEL)?;
    let row = |ns: &str, key: &str| json!({"base":{"entries":[{"namespace":ns,"key":key}]}});
    db.transaction(|w| {
        w.insert_data("First", &row("a", "x"))?;
        w.insert_data("First", &row("a", "y"))?;
        let id = w.insert_data("Second", &row("b", "x"))?;
        conflict(w.insert_data("First", &row("a", "x")).unwrap_err());
        conflict(w.insert_data("Second", &row("a", "x")).unwrap_err());
        conflict(w.replace_data(id, "Second", &row("a", "x")).unwrap_err());
        assert_eq!(w.get(id)?["data"], row("b", "x"));
        Ok(())
    })
}

#[test]
fn scalar_embedded_and_nested_collection_keys() -> anyhow::Result<()> {
    let mut db = Database::memory(&MODEL)?;
    let row = |code: Option<&str>, group: &str, key: &str, label: &str| json!({"code":code, "group":group, "detail":{"namespace":"n","key":key}, "labels":[[label]]});
    db.transaction(|w| {
        w.insert_data("Other", &row(Some("c"), "a", "x", "1"))?;
        w.insert_data("Other", &row(None, "a", "y", "2"))?;
        w.insert_data("Other", &row(None, "b", "x", "3"))?;
        for data in [
            row(Some("c"), "b", "y", "4"),
            row(None, "a", "x", "4"),
            row(None, "b", "y", "1"),
        ] {
            conflict(w.insert_data("Other", &data).unwrap_err());
        }
        Ok(())
    })
}

#[test]
fn constraints_participate_in_database_identity() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("data.sqlite");
    let unconstrained = Schema {
        definitions: MODEL.definitions,
        unique: &[],
    };
    drop(Database::create(&path, &unconstrained)?);
    assert!(Database::open(&path, &MODEL).is_err());
    Ok(())
}
