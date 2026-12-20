use super::*;
use rusqlite::Connection;
use serde_json::json;
use stuffbase_schema::{fields, Link, List, Parent, Set, Text, UInt};

fields! {
    pub static MODEL;
    Base: Abstract { id: Text }
    Entry: Value {
        position: Option<UInt>,
        owner_id: List<Option<Link<Base>>>,
        path: Option<List<Set<Option<Text>>>>,
    }
    Select: Entity {
        group: Parent<Base>,
        order: Option<Entry>,
        value: List<Option<Entry>>,
        from: Set<List<Entry>>,
    }
}

#[test]
fn nested_collections_and_optional_values_round_trip_and_replace() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    db.execute_batch(&ddl(&MODEL)?)?;
    db.execute("INSERT INTO entities VALUES(1,'Select')", [])?;
    let empty = json!({"position":null,"owner_id":[],"path":null});
    let linked = json!({"position":0,"owner_id":["1",null],"path":[[],[null,"", "x"]]});
    let data = json!({
        "group":{"id":""}, "order":empty,
        "value":{"positioned":[
            {"position":"-9223372036854775808", "value":linked},
            {"position":"-2", "value":null},
            {"position":"0", "value":empty},
            {"position":"9223372036854775807", "value":linked}
        ]},
        "from":[[],[linked,empty]]
    });
    let tx = db.transaction()?;
    write(&tx, &MODEL, 1, "Select", &data, false)?;
    tx.commit()?;
    assert_eq!(read(&db, &MODEL, 1, "Select")?, data);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM refs WHERE owner_id=1 AND target_id=1",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        3
    );
    let updated = json!({"group":{"id":"second"},"order":null,"value":[{"position":null,"owner_id":[],"path":[]}],"from":[]});
    let tx = db.transaction()?;
    write(&tx, &MODEL, 1, "Select", &updated, true)?;
    tx.commit()?;
    assert_eq!(read(&db, &MODEL, 1, "Select")?, updated);
    assert_eq!(
        db.query_row("SELECT count(*) FROM refs", [], |r| r.get::<_, i64>(0))?,
        0
    );
    Ok(())
}
