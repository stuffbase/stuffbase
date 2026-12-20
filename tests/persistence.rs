use anyhow::Result;
use rusqlite::Connection;
use serde_json::json;
use stuffbase::prelude::*;

fields! {
    pub static PARTS;
    Part: Entity { serial: Token, code: Blob, parent: Option<Link<Part>> }
}

#[test]
fn no_serialized_schema_and_snapshot_is_immutable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Database::memory(&PARTS)?;
    let snapshot = root.path().join("copy.db");
    db.transaction(|w| {
        w.insert_at(
            90,
            "Part",
            &json!({"serial":"A","code":"ff00","parent":"95"}),
        )?;
        w.insert_at(95, "Part", &json!({"serial":"B","code":""}))?;
        let result = w.query(serde_json::from_value(
            json!({"class":"Part","filters":[{"field":"Part.code","op":"eq","value":"ff00"}]}),
        )?)?;
        assert_eq!(result["total"], 1);
        assert_eq!(result["items"][0]["id"], 90);
        Ok(())
    })?;
    db.verify()?;
    db.snapshot(&snapshot)?;
    let before = std::fs::read(&snapshot)?;
    assert!(!before.windows(11).any(|w| w == b"definitions"));
    let conn = Connection::open(&snapshot)?;
    let length: i64 =
        conn.query_row("SELECT length(fingerprint) FROM schema_identity", [], |r| {
            r.get(0)
        })?;
    assert_eq!(length, 32);
    drop(conn);
    let stored = Database::open_readonly(&snapshot, &PARTS)?;
    assert_eq!(stored.ids()?, vec![90, 95]);
    assert_eq!(stored.get(90)?["data"]["parent"], "95");
    assert!(db.snapshot(&snapshot).is_err());
    assert_eq!(std::fs::read(snapshot)?, before);
    assert!(db
        .transaction(|w| w.insert_at(
            97,
            "Part",
            &json!({"serial":"C","code":"ff","parent":"999"})
        ))
        .is_err());
    assert_eq!(db.ids()?, vec![90, 95]);
    Ok(())
}
