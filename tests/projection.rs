use anyhow::Result;
use serde_json::{json, Value};
use stuffbase::{schema::*, Database};

#[path = "../examples/workshop/schema.rs"]
mod workshop;

fields! {
    pub static TREE;
    Unit: Entity {
        name: Token,
        parent: Option<Link<Unit>>,
        members: Option<List<Link<Unit>>>,
        note: Text,
    }
}

const BIG: &str = "9007199254740993";
const BIG_ID: i64 = 9007199254740993;

fn tree() -> Result<Database<'static>> {
    let mut db = Database::memory(&TREE)?;
    db.transaction(|w| {
        for (id, name, parent, members) in [
            (1, "root", None, json!([BIG, "2", BIG])),
            (2, "item10", Some("1"), json!(["1", BIG])),
            (3, "item3", Some("1"), json!([])),
            (4, "other", Some("2"), Value::Null),
            (BIG_ID, "item2", Some("1"), json!(["2"])),
        ] {
            w.insert_at(
                id,
                "Unit",
                &json!({"name":name,"parent":parent,"members":members,"note":""}),
            )?;
        }
        Ok(())
    })?;
    Ok(db)
}

fn ask(db: &Database<'_>, query: Value) -> Result<Value> {
    db.request("POST", "/api/query", &serde_json::to_vec(&query)?)
}

#[test]
fn typed_scalars_paths_and_nested_links() -> Result<()> {
    let db = tree()?;
    let page = ask(
        &db,
        json!({"class":"Unit","ids":[BIG,"1"],"select":{
            "parent":"Unit.parent", "via":"Unit.parent>Unit.name", "note":"Unit.note",
            "record":{"field":"Unit.parent","select":{"name":"Unit.name"}},
            "count":"<Unit.members[Unit].count"
        }}),
    )?;
    assert_eq!(
        page["items"],
        json!([
            {"id":BIG_ID,"type":"Unit","data":{"parent":"1","via":"root","note":"","record":{"id":1,"type":"Unit","data":{"name":"root"}},"count":2}},
            {"id":1,"type":"Unit","data":{"parent":null,"via":null,"note":"","record":null,"count":1}}
        ])
    );
    let empty = ask(&db, json!({"class":"Unit","ids":[BIG],"select":{}}))?;
    assert_eq!(
        empty["items"][0],
        json!({"id":BIG_ID,"type":"Unit","data":{}})
    );
    Ok(())
}

#[test]
fn lists_retain_duplicates_order_and_optional_presence() -> Result<()> {
    let db = tree()?;
    let result = ask(
        &db,
        json!({"class":"Unit","ids":["1","2","3","4"],"select":{
            "links":{"field":"Unit.members","select":{"name":"Unit.name","up":{"field":"Unit.parent","select":{}}}},
            "slice":{"field":"Unit.members","limit":1,"offset":1,"select":{}},
            "far":{"field":"Unit.members","offset":9223372036854775807_i64,"select":{}},
            "count":"Unit.members.count"
        }}),
    )?;
    let rows = &result["items"];
    let links = &rows[0]["data"]["links"]["items"];
    assert_eq!(links[0]["id"], BIG_ID);
    assert_eq!(links[0], links[2]);
    assert_eq!(links[0]["data"]["up"]["id"], 1);
    assert_eq!(rows[0]["data"]["count"], 3);
    assert_eq!(rows[2]["data"]["count"], 0);
    assert_eq!(
        rows[0]["data"]["slice"],
        json!({"items":[{"type":"Unit","id":2,"data":{}}],"total":3,"more":true})
    );
    assert_eq!(
        rows[1]["data"]["slice"],
        json!({"items":[{"type":"Unit","id":BIG_ID,"data":{}}],"total":2,"more":false})
    );
    assert_eq!(
        rows[0]["data"]["far"],
        json!({"items":[],"total":3,"more":false})
    );
    assert_eq!(
        rows[2]["data"]["links"],
        json!({"items":[],"total":0,"more":false})
    );
    assert_eq!(
        rows[3]["data"],
        json!({"links":null,"slice":null,"far":null,"count":null})
    );
    Ok(())
}

#[test]
fn reverse_distinct_and_per_owner_filtered_order() -> Result<()> {
    let db = tree()?;
    let result = ask(
        &db,
        json!({"class":"Unit","ids":["1","2",BIG],"select":{
            "children":{"field":"<Unit.parent[Unit]","select":{},"filters":[{"field":"Unit.name","op":"eq","value":"item2"}]},
            "ordered":{"field":"<Unit.parent[Unit]","select":{},"sort":[{"field":"Unit.name","dir":"asc"}],"limit":1},
            "sources":{"field":"<Unit.members[Unit]","select":{},"sort":[{"field":"Unit.name","dir":"desc"}]}
        }}),
    )?;
    let rows = &result["items"];
    assert_eq!(
        rows[0]["data"]["ordered"],
        json!({"items":[{"id":BIG_ID,"type":"Unit","data":{}}],"total":3,"more":true})
    );
    assert_eq!(rows[1]["data"]["ordered"]["items"][0]["id"], 4);
    assert_eq!(rows[0]["data"]["children"]["total"], 1);
    assert_eq!(rows[1]["data"]["children"]["total"], 0);
    assert_eq!(rows[2]["data"]["sources"]["total"], 2);
    assert_eq!(rows[2]["data"]["sources"]["items"][0]["id"], 1);
    Ok(())
}

#[test]
fn inherited_narrowing_and_member_filters() -> Result<()> {
    let mut db = Database::memory(&workshop::WORKSHOP)?;
    workshop::seed(&mut db)?;
    let result = ask(
        &db,
        json!({"class":"Cabinet","select":{"tools":{
            "field":"Cabinet.contents","class":"Tool","filters":[{"field":"Tool.inspections","member":[
                {"field":"Tool.inspections[].station.room","op":"eq","value":"北区"},
                {"field":"Tool.inspections[].level","op":"eq","value":"9"}
            ]}],"select":{"enabled":"Tool.enabled","serial":"Asset.serial","date":"Asset.received"}
        }}}),
    )?;
    assert_eq!(
        result["items"][0]["data"]["tools"],
        json!({"items":[{"type":"Tool","id":2,"data":{"enabled":true,"serial":"T-02","date":"2025-04-03"}}],"total":1,"more":false})
    );
    Ok(())
}

#[test]
fn rejects_malformed_or_invalid_selections_even_on_empty_pages() -> Result<()> {
    let db = Database::memory(&TREE)?;
    for body in [
        r#"{"class":"Unit","select":{"x":"Unit.name","x":"Unit.name"}}"#,
        r#"{"class":"Unit","select":{"a":{"field":"Unit.parent","select":{"x":"Unit.name","x":"Unit.name"}}}}"#,
        r#"{"class":"Unit","select":{"a":{"field":"Unit.parent","field":"Unit.parent","select":{}}}}"#,
    ] {
        assert!(
            db.request("POST", "/api/query", body.as_bytes()).is_err(),
            "{body}"
        );
    }
    for select in [
        json!(null),
        json!([]),
        json!({"":"Unit.name"}),
        json!({"x":"Unit.members"}),
        json!({"x":{"field":"Unit.name","select":{}}}),
        json!({"x":{"field":"Unit.parent","select":null}}),
        json!({"x":{"field":"Unit.parent","select":{"x":"unknown"}}}),
        json!({"x":{"field":"Unit.members","select":{},"filters":[{"field":"Unit.name","op":"contains","value":"z"}]}}),
        json!({"x":{"field":"Unit.members","select":{},"sort":[{"field":"Unit.name","dir":"bad"}]}}),
        json!({"x":{"field":"Unit.members","select":{},"limit":null}}),
        json!({"x":{"field":"Unit.members","select":{},"limit":101}}),
        json!({"x":{"field":"Unit.members","select":{},"class":"Other"}}),
        json!({"x":{"field":"Unit.members","select":{},"extra":true}}),
    ] {
        assert!(
            ask(&db, json!({"class":"Unit","select":select})).is_err(),
            "{select}"
        );
    }
    let mut nested = json!({});
    for depth in 1..=5 {
        nested = json!({"parent":{"field":"Unit.parent","select":nested}});
        assert_eq!(
            ask(&db, json!({"class":"Unit","select":nested})).is_ok(),
            depth <= 4
        );
    }
    Ok(())
}

#[test]
fn budgets_count_all_nodes_repeated_rows_and_escaped_bytes() -> Result<()> {
    let mut db = Database::memory(&TREE)?;
    let wide: Value = (0..64)
        .map(|i| (i.to_string(), json!("Unit.name")))
        .collect();
    assert!(ask(
        &db,
        json!({"class":"Unit","select":{
            "a":{"field":"Unit.parent","select":wide},"b":{"field":"Unit.parent","select":wide}
        }})
    )
    .is_err());
    db.transaction(|w| {
        w.insert_at(
            1,
            "Unit",
            &json!({"name":"root","note":"\n".repeat(50000),"parent":null,"members":vec!["1";100]}),
        )
    })?;
    for select in [
        json!({"a":{"field":"Unit.members","limit":100,"select":{"b":{"field":"Unit.members","limit":100,"select":{}}}}}),
        json!({"a":{"field":"Unit.members","limit":100,"select":{"note":"Unit.note"}}}),
    ] {
        let err = ask(&db, json!({"class":"Unit","select":select})).unwrap_err();
        assert!(err.to_string().contains("limit"), "{err:#}");
    }
    Ok(())
}
