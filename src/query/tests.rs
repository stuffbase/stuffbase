use super::*;
use crate::storage;
use stuffbase_schema::{Field as Property, Shape::*};

// A member may have its own absent, empty or non-empty collection. The
// same physical parent must be used for filtering, projection and replay.
const SCHEMA: Schema = Schema {
    unique: &[],
    definitions: &[
        Definition {
            name: "Shelf",
            kind: Kind::Entity,
            fields: &[
                Property {
                    name: "bins",
                    shape: List(&Object("Bin")),
                },
                Property {
                    name: "next",
                    shape: Option(&Link("Shelf")),
                },
            ],
        },
        Definition {
            name: "Bin",
            kind: Kind::Value,
            fields: &[
                Property {
                    name: "code",
                    shape: Shape::Named("Code", "Token"),
                },
                Property {
                    name: "tags",
                    shape: Option(&List(&Atom("Token"))),
                },
            ],
        },
    ],
};

struct Catalog;
impl storage::Adapter for Catalog {}
impl Adapter for Catalog {
    fn schema(&self) -> &Schema {
        &SCHEMA
    }
    fn load(&self, _: &Connection, id: i64, _: &mut BTreeSet<i64>) -> Result<Value> {
        Ok(json!(id))
    }
}

#[test]
fn nested_members_keep_their_parent_and_replay() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(&storage::ddl(&SCHEMA)?)?;
    let tx = db.unchecked_transaction()?;
    for (id, data) in [
        (
            1,
            json!({"bins":[{"code":"a","tags":["x","x"]},{"code":"b","tags":["y"]}]}),
        ),
        (
            2,
            json!({"bins":[{"code":"a"},{"code":"b","tags":[]}],"next":"1"}),
        ),
    ] {
        tx.execute("INSERT INTO entities VALUES (?, 'Shelf')", [id])?;
        storage::write(&tx, &SCHEMA, id, "Shelf", &data, false)?;
    }
    tx.commit()?;
    let model = class_model(&Catalog);
    assert_eq!(model["definitions"], SCHEMA.descriptor()["definitions"]);
    let fields = model["classes"][0]["fields"].as_array().unwrap();
    let code = "Shelf.bins[].code";
    let tags = "Shelf.bins[].tags";
    let count = "Shelf.bins[].tags.count";
    let field = |key: &str| fields.iter().find(|f| f["key"] == key).unwrap();
    assert_eq!(field(code)["kind"], "Token");
    assert_eq!(field(code)["named"], "Code");
    assert!(field(tags).get("named").is_none());
    assert_eq!(field(tags)["scopes"], json!(["Shelf.bins", tags]));
    assert_eq!(field(count)["scopes"], json!(["Shelf.bins"]));
    assert_eq!(field("Shelf.bins.count")["scopes"], json!([]));
    let query = |mut request: Value| {
        request["class"] = json!("Shelf");
        execute(&Catalog, &db, serde_json::from_value(request)?)
    };
    let a = json!({"field":code,"op":"eq","value":"a"});
    let in_a = |test: Value| query(json!({"filters":[{"field":"Shelf.bins","member":[a,test]}]}));
    assert_eq!(
        in_a(json!({"field":count,"op":"missing"}))?["items"],
        json!([2])
    );
    assert_eq!(
        in_a(json!({"field":count,"op":"eq","value":"0"}))?["items"],
        json!([])
    );
    assert_eq!(
        in_a(json!({"field":tags,"member":[{"field":tags,"op":"eq","value":"y"}]}))?["items"],
        json!([])
    );
    let choices = query(json!({"choices":{"field":tags,"within":[a]}}))?;
    assert_eq!(
        choices["choices"],
        json!([{"value":"x","label":"x","count":1}])
    );
    let groups = query(json!({"groups":[code,tags]}))?;
    let groups = groups["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 4);
    for group in groups {
        let page = query(json!({"filters":group["filters"]}))?;
        assert_eq!(page["total"], group["count"]);
        assert_eq!(page["total"], 1);
    }
    let linked =
        query(json!({"filters":[{"field":"Shelf.next>Shelf.bins[].tags","op":"eq","value":"x"}]}))?;
    assert_eq!(linked["items"], json!([2]));
    Ok(())
}
