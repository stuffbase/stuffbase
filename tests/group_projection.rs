use anyhow::Result;
use serde_json::{json, Value};
use stuffbase::{schema::*, Database};

fields! {
    pub static LOGBOOK;
    Reading: Entity { zone: Token, sequence: UInt }
}

#[test]
fn drill_keeps_continuous_axes_until_terminal_and_uses_record_order() -> Result<()> {
    let mut db = Database::memory(&LOGBOOK)?;
    db.transaction(|w| {
        for i in 0..2000 {
            w.insert_data(
                "Reading",
                &json!({"zone":if i%2==0 {"A"}else{"B"},"sequence":i}),
            )?;
        }
        Ok(())
    })?;
    let mut q = json!({"class":"Reading", "filters":[],
        "select":{"n":"Reading.sequence"}, "sort":[{"field":"Reading.sequence","dir":"asc"}],
        "group":{"by":["Reading.zone","Reading.sequence"],"select":{"area":"Reading.zone","extent":"Reading.sequence","n":"$count"},
            "sort":[{"field":"Reading.sequence","dir":"desc"}]}});
    let run = |q: &Value| db.request("POST", "/api/query", &serde_json::to_vec(q)?);
    let mut total = 2000;
    for level in 0..10 {
        let page = run(&q)?;
        assert_eq!(page["total"], total);
        if page["grouped"] == false {
            assert!(level >= 2);
            let rows = page["items"].as_array().unwrap();
            assert!(!rows.is_empty());
            assert!(rows
                .windows(2)
                .all(|r| r[0]["data"]["n"].as_u64() < r[1]["data"]["n"].as_u64()));
            q.as_object_mut().unwrap().remove("group");
            assert_eq!(run(&q)?, page);
            return Ok(());
        }
        let groups = page["groups"].as_array().unwrap();
        assert!(groups.len() > 1);
        assert!(groups
            .windows(2)
            .all(|r| r[0]["data"]["extent"]["upper"].as_u64()
                >= r[1]["data"]["extent"]["upper"].as_u64()));
        let mut slice = q.clone();
        slice["limit"] = json!(1);
        slice["offset"] = json!(1);
        assert_eq!(run(&slice)?["groups"][0], groups[1]);
        let first = &groups[0];
        assert_eq!(first["data"]["n"], first["count"]);
        total = first["count"].as_u64().unwrap();
        q["filters"]
            .as_array_mut()
            .unwrap()
            .extend(first["filters"].as_array().unwrap().iter().cloned());
        q["group"]["by"] = json!(["Reading.sequence"]);
        q["group"]["select"].as_object_mut().unwrap().remove("area");
    }
    panic!("continuous grouping did not terminate");
}

#[test]
fn strict_contexts_are_checked_before_execution_and_save() -> Result<()> {
    let db = Database::memory(&LOGBOOK)?;
    let old = json!({"class":"Reading","groups":["Reading.zone"],"sort":[{"field":"$count","dir":"desc"}]});
    let valid = json!({"class":"Reading","select":{"n":"Reading.sequence"},"sort":[{"field":"Reading.sequence","dir":"asc"}],"group":{"by":["Reading.zone"],"select":{"n":"$count"},"sort":[{"field":"$count","dir":"desc"}]}});
    for q in [old, valid.clone()] {
        db.validate_saved_query(&serde_json::to_vec(&q)?)?;
    }
    for (path, value) in [
        ("/group/by", json!([])),
        ("/group/sort/0/field", json!("Reading.sequence")),
        ("/sort/0/field", json!("$count")),
        ("/select/n", json!("$count")),
        ("/group/select/n", json!("Reading.sequence")),
        ("/group/sort/0/dir", json!("sideways")),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let bytes = serde_json::to_vec(&bad)?;
        assert!(db.validate_saved_query(&bytes).is_err());
        assert!(db.request("POST", "/api/query", &bytes).is_err());
    }
    for q in [
        r#"{"class":"Reading","group":{"by":["Reading.zone"]},"groups":[]}"#,
        r#"{"class":"Reading","group":{"by":["Reading.zone"],"select":{"a":"Reading.zone","a":"$count"}}}"#,
        r#"{"class":"Reading","group":{"by":["Reading.zone"],"sort":[["$count","desc"]]}}"#,
    ] {
        assert!(db.request("POST", "/api/query", q.as_bytes()).is_err());
    }
    Ok(())
}

#[path = "../examples/workshop/schema.rs"]
mod workshop;

fn ask(db: &Database<'_>, class: &str, by: &[&str], select: Value) -> Result<Value> {
    let query = json!({"class":class,"select":{},"group":{
        "by":by,"select":select,"sort":[{"field":"$count","dir":"desc"}]
    }});
    db.request("POST", "/api/query", &serde_json::to_vec(&query)?)
}

#[test]
fn projected_axes_preserve_typed_bounds_and_replay_metadata() -> Result<()> {
    let mut db = Database::memory(&workshop::WORKSHOP)?;
    workshop::seed(&mut db)?;
    let by = [
        "Tool.enabled",
        "Asset.received",
        "Asset.location.shelf",
        "Asset.owner>Technician.name",
    ];
    let page = ask(
        &db,
        "Tool",
        &by,
        json!({
            "active":by[0],"date":by[1],"shelf":by[2],"owner":by[3],"size":"$count"
        }),
    )?;
    let group = &page["groups"][0];
    assert_eq!(
        group["data"],
        json!({
            "active":true,"date":{"lower":"2025-04-03","upper":"2025-04-03"},
            "shelf":{"lower":1,"upper":2},"owner":"Alex","size":2
        })
    );
    assert_eq!(group["count"], 2);
    assert_eq!(group["parts"][2]["filter"]["op"], "range");
    assert!(group["filters"].is_array());
    assert!(group.get("samples").is_none());
    Ok(())
}

#[test]
fn reverse_key_is_one_record_with_nested_pages_and_optional_narrowing() -> Result<()> {
    let mut db = Database::memory(&workshop::WORKSHOP)?;
    workshop::seed(&mut db)?;
    let key = "<Asset.owner[Asset]";
    let page = ask(
        &db,
        "Technician",
        &[key],
        json!({
            "key":key,"tool":{"field":key,"class":"Tool","select":{
                "serial":"Asset.serial","owner":{"field":"Asset.owner","select":{
                    "tools":{"field":"<Asset.owner[Tool]","sort":[{"field":"Asset.serial","dir":"asc"}],
                        "offset":1,"limit":1,"filters":[{"field":"Tool.enabled","op":"eq","value":"true"}],
                        "select":{"serial":"Asset.serial"}}
                }}
            }}
        }),
    )?;
    let groups = page["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 4);
    let group = |id: Value| groups.iter().find(|g| g["data"]["key"] == id).unwrap();
    let tool = &group(json!("1"))["data"]["tool"];
    assert_eq!(tool["id"], 1);
    assert_eq!(tool["type"], "Tool");
    assert_eq!(tool["data"]["serial"], "T-01");
    assert_eq!(
        tool["data"]["owner"]["data"]["tools"],
        json!({
            "total":2,"more":false,"items":[{"id":2,"type":"Tool","data":{"serial":"T-02"}}]
        })
    );
    assert_eq!(group(json!("3"))["data"], json!({"key":"3","tool":null}));
    assert_eq!(group(Value::Null)["data"], json!({"key":null,"tool":null}));
    assert_eq!(group(Value::Null)["parts"][0]["filter"]["value"], "0");
    let partners = ask(
        &db,
        "Tool",
        &["Tool.partner"],
        json!({"key":"Tool.partner"}),
    )?;
    assert!(partners["groups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["data"] == json!({"key":null}) && g["parts"][0]["filter"]["op"] == "missing"));
    Ok(())
}

#[test]
fn empty_groups_still_validate_keys_arguments_depth_and_total_nodes() -> Result<()> {
    let db = Database::memory(&workshop::WORKSHOP)?;
    let key = "Tool.partner";
    let query = |select| ask(&db, "Tool", &[key, "Tool.enabled"], select);
    for select in [
        json!({"x":"Asset.serial"}),
        json!({"x":"Tool.partner>Asset.serial"}),
        json!({"x":{"field":"Asset.owner","select":{}}}),
        json!({"x":{"field":"Tool.enabled","select":{}}}),
        json!({"x":{"field":key,"class":"Cabinet","select":{}}}),
        json!({"x":{"field":key,"select":{"bad":"unknown"}}}),
        json!({"x":{"field":key,"select":{},"filters":[]}}),
        json!({"x":{"field":key,"select":{},"sort":[]}}),
        json!({"x":{"field":key,"select":{},"limit":1}}),
        json!({"x":{"field":key,"select":{},"offset":0}}),
    ] {
        assert!(query(select.clone()).is_err(), "{select}");
    }
    let mut nested = json!({});
    for depth in 1..=5 {
        nested = json!({"next":{"field":key,"select":nested}});
        assert_eq!(query(nested.clone()).is_ok(), depth <= 4);
    }
    let wide: Value = (0..64)
        .map(|i| (format!("a{i}"), json!("Asset.serial")))
        .collect();
    assert!(
        query(json!({"a":{"field":key,"select":wide},"b":{"field":key,"select":wide}})).is_err()
    );
    Ok(())
}

fields! {
    pub static TREE;
    Unit: Entity { name: Token, members: List<Link<Unit>>, note: Text }
}

#[test]
fn repeated_key_subtrees_share_row_and_escaped_byte_limits() -> Result<()> {
    let mut db = Database::memory(&TREE)?;
    let id = 9_007_199_254_740_993_i64;
    db.transaction(|w| {
        for n in 0..30 {
            w.insert_at(
                id + n,
                "Unit",
                &json!({
                    "name":format!("name{n}"),"members":vec![id.to_string();100],
                    "note":if n==0 { "\n".repeat(50_000) } else { String::new() }
                }),
            )?;
        }
        Ok(())
    })?;
    let key = "Unit.members";
    let query = |select| ask(&db, "Unit", &[key, "Unit.name"], select);
    let page = query(json!({"id":key,"record":{"field":key,"select":{}}}))?;
    assert_eq!(page["groups"][0]["data"]["id"], id.to_string());
    assert_eq!(page["groups"][0]["data"]["record"]["id"], id);
    let edge = json!({"field":key,"select":{"children":{"field":key,"limit":100,"select":{}}}});
    for (select, limit) in [
        (json!({"a":edge,"b":edge}), "row limit"),
        (
            json!({"a":{"field":key,"select":{"x":"Unit.note","y":"Unit.note","z":"Unit.note"}}}),
            "byte limit",
        ),
    ] {
        let error = query(select).unwrap_err();
        assert!(error.to_string().contains(limit), "{error:#}");
    }
    Ok(())
}
