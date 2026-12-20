#[path = "../examples/workshop/schema.rs"]
mod workshop;
use anyhow::Result;
use serde_json::{json, Value};
use stuffbase::{schema::*, Database};
use workshop::*;

fn ask(db: &Database<'_>, request: Value) -> Result<Value> {
    db.request("POST", "/api/query", &serde_json::to_vec(&request)?)
}

#[test]
fn independent_database_and_browser_contract() -> Result<()> {
    let mut db = Database::memory(&WORKSHOP)?;
    seed(&mut db)?;
    let model = db.request("GET", "/api/model", &[])?;
    assert_eq!(model["definitions"], WORKSHOP.descriptor()["definitions"]);
    let tools = model["classes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Tool")
        .unwrap();
    assert_eq!(tools["parent"], "Asset");
    let find = |k: &str| {
        tools["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == k)
            .unwrap()
    };
    assert_eq!(find("Asset.serial")["kind"], "Token");
    assert_eq!(find("Asset.location.room")["nullable"], true);
    assert_eq!(
        find("Tool.inspections[].station.room")["collection"],
        "Tool.inspections"
    );
    assert_eq!(find("Tool.inspections[].level")["sortable"], false);
    assert_eq!(find("Tool.inspections.count")["sortable"], true);
    let all = ask(
        &db,
        json!({"class":"Asset","cards":true,"sort":[{"field":"Asset.serial","dir":"asc"}]}),
    )?;
    assert_eq!(all["total"], 3);
    assert_eq!(all["items"][0]["type"], "Cabinet");
    assert_eq!(all["cards"]["1"], db.get(1)?);
    let got = db.request("POST", "/api/get", br#"["2",1,"2"]"#)?;
    assert_eq!(got, json!([db.get(2)?, db.get(1)?, db.get(2)?]));
    assert_eq!(db.backlinks(1)?, vec![2, 3]);
    assert_eq!(db.read::<Tool>(2)?.partner.unwrap().id(), Some(1));
    let linked = ask(
        &db,
        json!({"class":"Loan","filters":[{"field":"Loan.equipment>Asset.location.room","op":"eq","value":"南区"}]}),
    )?;
    assert_eq!(linked["total"], 1);
    assert_eq!(
        ask(&db, json!({"class":"Loan","search":"夜班"}))?["total"],
        1
    );
    assert!(ask(&db,json!({"class":"Loan","filters":[{"field":"Loan.equipment>Tool.enabled","op":"eq","value":"true"}]})).is_err());
    assert!(db.request("POST", "/api/get", br#"["+1"]"#).is_err());
    assert!(db.request("POST", "/api/insert", b"{}").is_err());
    Ok(())
}

#[test]
fn nested_members_choices_and_replay() -> Result<()> {
    let mut db = Database::memory(&WORKSHOP)?;
    seed(&mut db)?;
    let room = json!({"field":"Tool.inspections[].station.room","op":"eq","value":"北区"});
    let level = json!({"field":"Tool.inspections[].level","op":"eq","value":"9"});
    let flat = ask(&db, json!({"class":"Tool","filters":[room,level]}))?;
    assert_eq!(flat["total"], 2);
    let bound = ask(
        &db,
        json!({"class":"Tool","filters":[{"field":"Tool.inspections","member":[room,level]}]}),
    )?;
    assert_eq!(bound["total"], 1);
    assert_eq!(bound["items"][0]["data"]["asset"]["serial"], "T-02");
    let choices = ask(
        &db,
        json!({"class":"Tool","choices":{"field":"Tool.inspections[].station.room","search":"北"}}),
    )?;
    assert_eq!(choices["choices"][0]["count"], 2);
    let groups = ask(
        &db,
        json!({"class":"Asset","cards":true,"groups":["Asset.location.room"]}),
    )?;
    assert_eq!(groups["groups"].as_array().unwrap().len(), 2);
    for g in groups["groups"].as_array().unwrap() {
        let drill = ask(&db, json!({"class":"Asset","filters":g["filters"]}))?;
        assert_eq!(drill["total"], g["count"]);
        assert!(drill["items"]
            .as_array()
            .unwrap()
            .contains(&g["samples"][0]));
    }
    Ok(())
}

#[test]
fn invalid_writes_do_not_leak_and_file_reopen_checks_schema() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("workshop.sqlite");
    let mut db = Database::create(&path, &WORKSHOP)?;
    seed(&mut db)?;
    let mut tool = db.read::<Tool>(1)?;
    tool.asset.0.received = DateTime("2023-02-29".into());
    assert!(db.replace(1, &tool).is_err());
    for target in [4, 999] {
        let bad = Loan {
            equipment: Link::new(target),
            comment: "wrong target".into(),
        };
        assert!(db.insert(&bad).is_err());
    }
    let mut tool = db.read::<Tool>(1)?;
    tool.partner = Some(Link::new(2));
    db.replace(1, &tool)?;
    let stop: Result<()> = db.transaction(|tx| {
        tx.insert(&tool)?;
        assert_eq!(tx.get(1)?["type"], "Tool");
        anyhow::bail!("domain check rejected")
    });
    assert!(stop.is_err());
    assert_eq!(ask(&db, json!({"class":"Tool"}))?["total"], 2);
    assert_eq!(ask(&db, json!({"class":"Loan"}))?["total"], 1);
    drop(db);
    assert!(Database::create(&path, &WORKSHOP).is_err());
    assert!(Database::open(&path, &OTHER).is_err());
    let mut reopened = Database::open_readonly(&path, &WORKSHOP)?;
    assert_eq!(reopened.read::<Tool>(1)?, tool);
    assert!(reopened.insert(&tool).is_err());
    Ok(())
}

fields! {
    pub static OTHER;
    Matrix: Entity {
        rows: List<List<Option<UInt>>>,
        notes: Option<List<Text>>,
        flags: Set<Set<Token>>,
    }
}

#[test]
fn arbitrary_wrappers_and_sparse_positions_round_trip() -> Result<()> {
    let mut db = Database::memory(&OTHER)?;
    let mut data = json!({"rows":{"positioned":[{"position":"-8","value":[7,null,9]},{"position":"123456789012345678","value":[]}]},"flags":[["a","b"],["c"]],"notes":null});
    let id = db.transaction(|tx| tx.insert_data("Matrix", &data))?;
    assert_eq!(db.get(id)?["data"], data);
    data["notes"] = json!([]);
    data["rows"] = json!([[null], [], [5, 6]]);
    db.transaction(|tx| tx.replace_data(id, "Matrix", &data))?;
    assert_eq!(db.get(id)?["data"], data);
    for bad in [
        json!({"extra":null}),
        json!({"rows":[[false]]}),
        json!({"flags":[["a","b"],["b","a"]]}),
        json!({"rows":{"deferred":true}}),
    ] {
        let mut input = data.clone();
        input
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(db
            .transaction(|tx| tx.replace_data(id, "Matrix", &input))
            .is_err());
        assert_eq!(db.get(id)?["data"], data);
    }
    assert!(db.backlinks(id)?.is_empty());
    Ok(())
}

type Deep = List<List<List<List<List<List<Pair>>>>>>;
fields! {
    pub static GROUPS;
    Pair: Value { a:Token, b:Token }
    Row: Entity {
        tags: List<Option<Token>>,
        nums: List<UInt>,
        times: List<DateTime>,
        deep: Deep,
        nested: List<Option<Set<Token>>>,
    }
}

#[test]
fn groups_replay_even_with_duplicates_nulls_and_six_collection_layers() -> Result<()> {
    let mut db = Database::memory(&GROUPS)?;
    for (tags, nums, times, nested) in [
        (
            json!([]),
            json!([1, 1, 2, 3]),
            json!(["2022", "2022"]),
            json!([]),
        ),
        (
            json!([null, "x"]),
            json!([4, 5, 6, 7, 8]),
            json!(["2023"]),
            json!([null, [], ["x"]]),
        ),
        (
            json!(["y"]),
            json!([9, 10, 11, 12]),
            json!(["2024"]),
            json!([["y"]]),
        ),
    ] {
        db.transaction(|w| {
            w.insert_data(
                "Row",
                &json!({"tags":tags,"nums":nums,"times":times,"nested":nested,
            "deep":[[[[[[{"a":"X","b":"Y"}]]]]]]}),
            )
        })?;
    }
    let model = db.model();
    assert!(model["limits"]["memberDepth"].as_u64().unwrap() >= 6);
    for request in [
        json!({"class":"Row","group":"Row.tags"}),
        json!({"class":"Row","group":"Row.nums"}),
        json!({"class":"Row","group":"Row.times"}),
        json!({"class":"Row","group":"Row.nested[]"}),
        json!({"class":"Row","groups":["Row.deep[][][][][][].a","Row.deep[][][][][][].b"]}),
    ] {
        let page = ask(&db, request.clone())?;
        assert_eq!(page["grouped"], true, "{request}");
        let buckets = page["groups"].as_array().unwrap();
        assert!(!buckets.is_empty());
        if request["group"] == "Row.tags" {
            assert_eq!(buckets.len(), 4);
        }
        for group in buckets {
            let filters = group
                .get("filters")
                .cloned()
                .unwrap_or_else(|| json!([group["filter"]]));
            let members = ask(&db, json!({"class":"Row","filters":filters}))?;
            assert_eq!(group["count"], members["total"], "{group}");
        }
    }
    Ok(())
}
