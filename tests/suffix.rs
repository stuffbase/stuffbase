use anyhow::Result;
use serde_json::{json, Value};
use stuffbase::{prelude::*, SavedQueries};

named_scalar!(pub Caption: Text);
named_scalar!(pub Batch: Token);
fields! {
    pub static LAB;
    Mark: Value { tag: Token, text: Text }
    Sample: Entity {
        caption: Option<Caption>, batch: Batch, parent: Option<Link<Sample>>, marks: List<Mark>
    }
}

fn fixture() -> Result<Database<'static>> {
    let mut db = Database::memory(&LAB)?;
    db.transaction(|w| {
        for (id, caption, batch, parent) in [
            (1, None, "A.1", None),
            (2, Some("x.TAG"), "A.1", Some("1")),
            (3, Some("x.tag"), "A.1", Some("1")),
            (4, Some("x\0.表"), "B.2", Some("1")),
            (5, Some("x.tag.extra"), "B.2", Some("1")),
            (6, Some("x%_é"), "B.2", Some("2")),
            (7, Some("xZé"), "B.2", Some("2")),
            (8, Some("xtag"), "B.2", Some("2")),
            (9, Some("x' OR 1=1 --"), "B.2", None),
        ] {
            let marks = match id {
                2 => json!([{"tag":"A","text":"one.表"},{"tag":"B","text":"two.X"}]),
                3 => json!([{"tag":"B","text":"three.表"},{"tag":"B","text":"also.表"}]),
                _ => json!([]),
            };
            w.insert_at(
                id,
                "Sample",
                &json!({"caption":caption,"batch":batch,"parent":parent,"marks":marks}),
            )?;
        }
        Ok(())
    })?;
    Ok(db)
}

fn suffix(field: &str, value: &str) -> Value {
    json!({"field":field,"op":"suffixAny","value":value})
}

fn query(db: &Database<'_>, mut request: Value) -> Result<Value> {
    request["class"] = json!("Sample");
    db.request("POST", "/api/query", &serde_json::to_vec(&request)?)
}

fn ids(page: &Value) -> Vec<i64> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect()
}

#[test]
fn advertised_only_on_text_and_token_and_matches_literal_bytes() -> Result<()> {
    let db = fixture()?;
    let model = db.model();
    let fields = model["classes"][0]["fields"].as_array().unwrap();
    let field = |key: &str| fields.iter().find(|f| f["key"] == key).unwrap();
    assert_eq!(field("Sample.caption")["named"], "Caption");
    assert_eq!(
        field("Sample.caption")["ops"],
        json!(["contains", "present", "missing", "suffixAny"])
    );
    assert_eq!(field("Sample.batch")["ops"], json!(["eq", "suffixAny"]));
    for f in fields {
        assert_eq!(
            f["ops"].as_array().unwrap().contains(&json!("suffixAny")),
            matches!(f["kind"].as_str(), Some("Text" | "Token"))
        );
    }
    for (value, expected) in [
        (".tag,.表,%_é", vec![3, 4, 6]),
        (".TAG,.tag", vec![2, 3]),
        ("x.tag", vec![3]),
        (".tag,tag", vec![3, 8]),
        ("%_e\u{301}", vec![]),
        ("' OR 1=1 --", vec![9]),
        ("x", vec![]),
    ] {
        let page = query(&db, json!({"filters":[suffix("Sample.caption", value)]}))?;
        assert_eq!(ids(&page), expected, "{value}");
        assert_eq!(page["total"], expected.len());
    }
    let mut parts = (0..14).map(|n| format!("p{n}")).collect::<Vec<_>>();
    parts.extend(["💡".repeat(32), ".1".to_owned()]);
    let filters = vec![suffix("Sample.batch", &parts.join(",")); 32];
    assert_eq!(ids(&query(&db, json!({"filters":filters}))?), [1, 2, 3]);
    Ok(())
}

#[test]
fn filtering_precedes_paging_and_grouping() -> Result<()> {
    let db = fixture()?;
    let filter = suffix("Sample.caption", ".tag,.表,%_é");
    let page = query(&db, json!({"filters":[filter],"offset":1,"limit":1}))?;
    assert_eq!(ids(&page), [4]);
    assert_eq!(page["total"], 3);
    assert_eq!(page["more"], true);
    let past = query(&db, json!({"filters":[filter],"offset":3}))?;
    assert!(ids(&past).is_empty());
    assert_eq!(past["total"], 3);
    let grouped = query(
        &db,
        json!({"filters":[filter],"group":{"by":["Sample.batch"]}}),
    )?;
    assert_eq!(grouped["total"], 3);
    assert_eq!(grouped["groups"][0]["count"], 1);
    assert_eq!(grouped["groups"][1]["count"], 2);
    for group in grouped["groups"].as_array().unwrap() {
        let mut replay = group["filters"].as_array().unwrap().clone();
        replay.push(filter.clone());
        assert_eq!(
            query(&db, json!({"filters":replay}))?["total"],
            group["count"]
        );
    }
    let legacy = query(&db, json!({"filters":[filter],"group":"Sample.batch"}))?;
    assert_eq!(legacy["grouped"], true);
    assert_eq!(legacy["total"], 3);
    Ok(())
}

#[test]
fn members_and_choice_context_keep_the_same_row() -> Result<()> {
    let db = fixture()?;
    let text = suffix("Sample.marks[].text", ".表,.Y");
    let tag = suffix("Sample.marks[].tag", "B");
    let choices = query(
        &db,
        json!({"choices":{"field":"Sample.marks[].tag","within":[text]}}),
    )?;
    assert_eq!(
        choices["choices"],
        json!([{"value":"A","label":"A","count":1},{"value":"B","label":"B","count":1}])
    );
    let flat = query(&db, json!({"filters":[text,tag]}))?;
    assert_eq!(ids(&flat), [2, 3]);
    let bound = query(
        &db,
        json!({"filters":[{"field":"Sample.marks","member":[text,tag]}]}),
    )?;
    assert_eq!(ids(&bound), [3]);
    assert_eq!(bound["total"], 1);
    Ok(())
}

#[test]
fn reverse_paths_and_nested_pages_round_trip_through_saved_queries() -> Result<()> {
    let db = fixture()?;
    let edge = "<Sample.parent[Sample]";
    let select = json!({"children":{"field":edge,"filters":[suffix("Sample.caption", ".tag,.表,%_é")],"select":{},"limit":1}});
    let first = db.get_selected(1, &serde_json::from_value(select.clone())?)?;
    assert_eq!(ids(&first["data"]["children"]), [3]);
    assert_eq!(first["data"]["children"]["total"], 2);
    assert_eq!(first["data"]["children"]["more"], true);
    let root = suffix("<Sample.parent[Sample]>Sample.caption", ".tag,.表,%_é");
    let q = json!({"class":"Sample","filters":[root],"select":select});
    let dir = tempfile::tempdir()?;
    let store = SavedQueries::open(dir.path().join("saved"))?;
    let body = json!({"action":"save","layout":"table","name":"Lab","query":q});
    let saved = db.read_api().with_saved(&store).request(
        "POST",
        "/api/saved",
        &serde_json::to_vec(&body)?,
    )?;
    let mut replay = saved["items"][0]["query"].clone();
    assert_eq!(replay, q);
    replay["select"]["children"]["offset"] = json!(1);
    let page = query(&db, replay)?;
    assert_eq!(ids(&page), [1, 2]);
    assert_eq!(ids(&page["items"][0]["data"]["children"]), [4]);
    let past = &page["items"][1]["data"]["children"];
    assert_eq!(past["total"], 1);
    assert!(ids(past).is_empty());
    Ok(())
}

#[test]
fn invalid_lists_and_operands_fail_even_on_empty_data_and_on_save() -> Result<()> {
    let db = Database::memory(&LAB)?;
    let reject = |q: Value| -> Result<()> {
        let bytes = serde_json::to_vec(&q)?;
        assert!(db.request("POST", "/api/query", &bytes).is_err(), "{q}");
        assert!(db.validate_saved_query(&bytes).is_err(), "{q}");
        Ok(())
    };
    let key = "Sample.caption";
    for bad in [
        "",
        ",",
        "a,",
        ",a",
        "a,,b",
        "a,a",
        "a,b,a",
        " a",
        "a, b",
        "a ,b",
        "a\u{3000}",
        "a\0b",
        "a\nb",
        "a\u{85}b",
        "a\u{7f}b",
        "1,2,3,4,5,6,7,8,9,a,b,c,d,e,f,g,h",
        &format!("{}a", "💡".repeat(32)),
    ] {
        reject(json!({"class":"Sample","filters":[suffix(key,bad)]}))?;
    }
    for bad in [
        suffix("Sample.parent", "1"),
        suffix("Sample.marks.count", "1"),
        json!({"field":key,"op":"suffixAny"}),
        json!({"field":key,"op":"suffixAny","value":null}),
        json!({"field":key,"op":"suffixAny","value":1}),
        json!({"field":key,"op":"suffixAny","value":["a","b"]}),
        json!({"field":key,"op":"suffixAny","value":"a","end":"b"}),
    ] {
        reject(json!({"class":"Sample","filters":[bad]}))?;
    }
    reject(
        json!({"class":"Sample","select":{"children":{"field":"<Sample.parent[Sample]","filters":[suffix(key,"a,a")],"select":{}}}}),
    )?;
    Ok(())
}
