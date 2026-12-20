use anyhow::Result;
use rusqlite::{types::Value as Sql, Connection};
use serde_json::json;
use stuffbase::{
    schema::*,
    storage::{Adapter, Standard},
    Database,
};

named_scalar!(pub Chunk: Blob);
fields! {
    pub static MODEL;
    Packet: Entity {
        payload: Blob,
        extra: Option<Blob>,
        parts: Vec<Option<Chunk>>,
        tags: Set<Blob>,
    }
}

#[test]
fn shape_and_borrowed_bytes() {
    assert_eq!(Blob::SHAPE, Shape::Atom("Blob"));
    assert_eq!(Chunk::SHAPE, Shape::Named("Chunk", "Blob"));
    let parts = vec![Some(Chunk(Blob::default())), None];
    let mut paths = Vec::new();
    parts.visit("parts", &mut |path, leaf| {
        paths.push(path.to_owned());
        match path {
            "parts[0]" => assert_eq!(leaf, Leaf::Named("Chunk", &Leaf::Bytes(&[]))),
            "parts[1]" => assert_eq!(leaf, Leaf::Missing),
            _ => panic!("unexpected path: {path}"),
        }
    });
    assert_eq!(paths, ["parts[0]", "parts[1]"]);
}

#[test]
fn canonical_wire_format() -> Result<()> {
    let mut db = Database::memory(&MODEL)?;
    for bad in [
        json!("0"),
        json!("AA"),
        json!("0fF0"),
        json!("+1"),
        json!("0x00"),
        json!(" 0"),
        json!("é"),
        json!(null),
        json!(12),
        json!([0]),
    ] {
        assert!(
            serde_json::from_value::<Blob>(bad.clone()).is_err(),
            "{bad}"
        );
        let data = json!({"payload":bad, "parts":[], "tags":[]});
        assert!(
            db.transaction(|w| w.insert_data("Packet", &data)).is_err(),
            "{bad}"
        );
    }
    let all = Blob((0..=255).collect());
    let wire = serde_json::to_value(&all)?;
    assert_eq!(wire, hex::encode(&all.0));
    assert_eq!(serde_json::from_value::<Blob>(wire)?, all);
    Ok(())
}

#[test]
fn native_blob_distinguishes_empty_from_null() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("packets.sqlite");
    let mut db = Database::create(&path, &MODEL)?;
    let mut packet = Packet {
        payload: Blob(vec![0, 0xab, 0xff]),
        extra: None,
        parts: vec![
            None,
            Some(Chunk(Blob::default())),
            Some(Chunk(Blob(vec![5]))),
        ],
        tags: Set::from([Blob(vec![255]), Blob::default()]),
    };
    let id = db.insert(&packet)?;
    assert_eq!(db.read::<Packet>(id)?, packet);
    assert_eq!(db.get(id)?["data"]["payload"], "00abff");
    let conn = Connection::open(path)?;
    let sql = format!(
        "SELECT {}, {} FROM {} WHERE id=?",
        Standard.column("payload"),
        Standard.column("extra"),
        Standard.table("Packet")
    );
    let stored = || {
        conn.query_row(&sql, [id], |r| {
            Ok((r.get::<_, Sql>(0)?, r.get::<_, Sql>(1)?))
        })
    };
    assert_eq!(stored()?, (Sql::Blob(packet.payload.0.clone()), Sql::Null));
    packet.extra = Some(Blob::default());
    db.replace(id, &packet)?;
    assert_eq!(stored()?.1, Sql::Blob(vec![]));
    assert_eq!(db.get(id)?["data"]["extra"], "");
    assert_eq!(db.read::<Packet>(id)?, packet);
    Ok(())
}
