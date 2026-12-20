use anyhow::Result;
use serde_json::{json, Value};
use stuffbase::prelude::*;

// Routing must use the declared field, not just the two endpoint IDs. The
// same person can be an owner, reviewer and participant on the same object.
fields! {
    pub static GRAPH;
    Party: Abstract { name: Token }
    Person: Entity { base: Parent<Party> }
    Team: Entity { base: Parent<Party> }
    Entry: Value { person: Link<Party> }
    Event: Abstract { owner: Option<Link<Party>>, date: DateTime }
    Note: Entity { event: Parent<Event>, reviewer: Option<Link<Person>>, mentions: List<Entry>, text: Text }
    Visit: Entity { event: Parent<Event>, site: Token }
}

fn fixture() -> Result<Database<'static>> {
    let mut sb = Database::memory(&GRAPH)?;
    sb.transaction(|w| {
        for (id,kind,name) in [(1,"Person","A"),(2,"Person","B"),(3,"Person","C"),(4,"Team","D")] {
            w.insert_at(id,kind,&json!({"base":{"name":name}}))?;
        }
        for (id,who,reviewer,mentions,text,date) in [
            (5,Some("1"),"2",vec!["2","2","4"],"apple","2025"),
            (6,Some("1"),"1",vec!["1"],"pear","2024"),
            (7,Some("2"),"1",vec!["1"],"pear","2025"),
            (8,None,"3",vec![],"lime","2023"),
        ] {
            let members:Vec<_>=mentions.into_iter().map(|m|json!({"person":m})).collect();
            w.insert_at(id,"Note",&json!({"event":{"owner":who,"date":date},"reviewer":reviewer,"mentions":members,"text":text}))?;
        }
        w.insert_at(9,"Visit",&json!({"event":{"owner":"2","date":"2022"},"site":"B"}))?;
        Ok(())
    })?;
    Ok(sb)
}

fn ask(sb: &Database<'_>, query: Value) -> Result<Value> {
    sb.query(serde_json::from_value(query)?)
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
fn declared_field_and_subtype_are_discovered_not_stored() -> Result<()> {
    let sb = fixture()?;
    let model = sb.model();
    assert_eq!(model["definitions"], GRAPH.descriptor()["definitions"]);
    let fields = |kind: &str| {
        model["classes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == kind)
            .unwrap()["fields"]
            .as_array()
            .unwrap()
    };
    for class in ["Party", "Person", "Team"] {
        let f = fields(class)
            .iter()
            .find(|f| f["key"] == "<Event.owner[Note]")
            .unwrap();
        assert_eq!(
            f["reverse"],
            json!({"field":"Event.owner","source":"Note","declared":"Event"})
        );
        assert_eq!(f["scopes"], json!(["<Event.owner[Note]"]));
        assert_eq!(f["target"], "Note");
        assert!(f["many"] == true && f["sortable"] == false && f["choices"] == true);
    }
    assert!(!fields("Team")
        .iter()
        .any(|f| f["key"] == "<Note.reviewer[Note]"));
    let page = ask(
        &sb,
        json!({"class":"Person","sort":[{"field":"<Event.owner[Note].count","dir":"desc"}],
        "select":{"notes":"<Event.owner[Note].count","events":"<Event.owner[Event].count","reviews":"<Note.reviewer[Note].count","mentions":"<Note.mentions[].person[Note].count"}}),
    )?;
    assert_eq!(ids(&page), [1, 2, 3]);
    assert_eq!(
        page["items"][1]["data"],
        json!({"notes":1,"events":2,"reviews":1,"mentions":1})
    );
    assert_eq!(
        page["items"][2]["data"],
        json!({"notes":0,"events":0,"reviews":1,"mentions":0})
    );
    Ok(())
}

#[test]
fn traversal_choices_same_member_group_and_replay() -> Result<()> {
    let sb = fixture()?;
    let text = json!({"field":"<Event.owner[Note]>Note.text","op":"contains","value":"pear"});
    let date = json!({"field":"<Event.owner[Note]>Event.date","op":"eq","value":"2025"});
    assert_eq!(
        ids(&ask(&sb, json!({"class":"Person","filters":[text,date]}))?),
        [1, 2]
    );
    assert_eq!(
        ids(&ask(
            &sb,
            json!({"class":"Person","filters":[{"field":"<Event.owner[Note]","member":[text,date]}]})
        )?),
        [2]
    );
    let choices = ask(
        &sb,
        json!({"class":"Person","choices":{"field":"<Event.owner[Note]>Note.reviewer","within":[date]}}),
    )?;
    assert_eq!(choices["choices"].as_array().unwrap().len(), 2);
    let result = ask(
        &sb,
        json!({"class":"Person","groups":["<Event.owner[Note]>Note.reviewer","<Event.owner[Note]>Event.date"],"cards":true}),
    )?;
    assert_eq!(result["grouped"], true);
    for bucket in result["groups"].as_array().unwrap() {
        let replay = ask(&sb, json!({"class":"Person","filters":bucket["filters"]}))?;
        assert_eq!(replay["total"], bucket["count"], "{bucket}");
    }
    let via = "Event.owner><Event.owner[Visit].count";
    let result = ask(
        &sb,
        json!({"class":"Note","filters":[{"field":via,"op":"eq","value":"1"}]}),
    )?;
    assert_eq!(ids(&result), [7]);
    let result = ask(
        &sb,
        json!({"class":"Note","filters":[{"field":via,"op":"missing"}]}),
    )?;
    assert_eq!(ids(&result), [8]);
    assert_eq!(
        ids(&ask(
            &sb,
            json!({"class":"Person","filters":[{"field":"<Event.owner[Note]","op":"missing"}]})
        )?),
        [3]
    );
    Ok(())
}

#[test]
fn get_and_query_share_exactly_the_same_selection() -> Result<()> {
    let mut sb = fixture()?;
    let select = json!({"name":"Party.name","latest":{"field":"<Event.owner[Note]","sort":[{"field":"Event.date","dir":"desc"}],"limit":1,
        "select":{"body":"Note.text","reviewer":{"field":"Note.reviewer","select":{"name":"Party.name"}}}}});
    let shape: Select = serde_json::from_value(select.clone())?;
    let got = sb.get_selected(1, &shape)?;
    assert_eq!(
        got["data"],
        json!({"name":"A","latest":{"items":[{"id":5,"type":"Note","data":{"body":"apple","reviewer":{"id":2,"type":"Person","data":{"name":"B"}}}}],"total":2,"more":true}})
    );
    assert_eq!(
        got,
        sb.request(
            "POST",
            "/api/get",
            &serde_json::to_vec(&json!({"id":"1","select":select}))?
        )?
    );
    assert_eq!(
        got,
        ask(&sb, json!({"class":"Person","ids":["1"],"select":select}))?["items"][0]
    );
    let old = sb.request("POST", "/api/get", br#"[1,"1"]"#)?;
    assert_eq!(old, json!([sb.get(1)?, sb.get(1)?]));
    sb.transaction(|w| {
        w.replace_data(1, "Person", &json!({"base":{"name":"changed"}}))?;
        assert_eq!(w.get_selected(1, &shape)?["data"]["name"], "changed");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn never_silently_widen_bad_paths_or_incompatible_modes() -> Result<()> {
    let sb = fixture()?;
    for k in [
        "<Event.owner[Party]",
        "<Note.text[Note]",
        "<Note.owner[Note]",
        "<Event.owner[Event]>Note.text",
        "<Event.owner[Note]>Unknown.name",
        "<Event.owner[Note]><Event.owner[Note]",
    ] {
        assert!(
            ask(
                &sb,
                json!({"class":"Person","filters":[{"field":k,"op":"eq","value":"1"}]})
            )
            .is_err(),
            "{k}"
        );
    }
    for mut q in [
        json!({"cards":true}),
        json!({"group":"Party.name"}),
        json!({"choices":{"field":"Party.name"}}),
    ] {
        q["class"] = json!("Person");
        q["select"] = json!({});
        assert!(ask(&sb, q).is_err());
    }
    for s in [
        r#"{"id":"1","select":null}"#,
        r#"{"id":1,"select":{},"cards":true}"#,
        r#"{"id":1}"#,
        r#"{"id":1,"select":{"a":"Party.name","a":"Party.name"}}"#,
    ] {
        assert!(sb.request("POST", "/api/get", s.as_bytes()).is_err());
    }
    Ok(())
}
