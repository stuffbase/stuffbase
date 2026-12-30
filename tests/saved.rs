use anyhow::Result;
use serde_json::json;
use std::fs;
use stuffbase::{schema::*, Database, SavedQueries};

fields! {
    pub static INVENTORY;
    Unit: Entity { name: Token, parent: Option<Link<Unit>> }
}
fields! {
    pub static OTHER;
    Other: Entity { note: Text }
}

const SAVE: &str = r#"{"action":"save","name":"  Example  ","layout":"table","query":{"class":"Unit","filters":[],"groups":[],"sort":[],"offset":40,"select":{"z":"Unit.name","a":{"field":"Unit.parent","select":{"y":"Unit.name","b":"Unit.parent"}}}}}"#;
const PATH: &str = "/api/saved";
const VIEW: &str = r#"{"record":{"renderer":"unknown.card-1_a","fields":{"z":{"renderer":"z"},"a":{"layout":"grid","fields":{"y":{"renderer":"y"},"b":{"renderer":"b"}}}}},"group":{"renderer":"group"}}"#;

fn with_view(view: &str) -> String {
    format!(r#"{{"presentation":{view},{}"#, &SAVE[1..])
}

#[test]
fn whole_query_projects_only_selected_fields_in_groups_and_after_drill() -> Result<()> {
    let mut sb = Database::memory(&INVENTORY)?;
    sb.transaction(|writer| {
        for (id, name, parent) in [(1, "A", None), (2, "B", Some("1")), (3, "B", Some("1"))] {
            writer.insert_at(id, "Unit", &json!({"name":name,"parent":parent}))?;
        }
        Ok(())
    })?;
    let folder = tempfile::tempdir()?;
    let store = SavedQueries::open(folder.path().join("views"))?;
    let api = sb.read_api().with_saved(&store);
    let q = json!({"class":"Unit","search":"B","groups":["Unit.name"],"sort":[{"field":"$count","dir":"desc"}],"filters":[{"field":"Unit.parent","op":"present"}],"select":{"p":{"field":"Unit.parent","select":{"n":"Unit.name"}}}});
    let save = json!({"action":"save","layout":"grid","name":"grouped","query":q});
    let saved = api.request("POST", PATH, &serde_json::to_vec(&save)?)?;
    assert_eq!(saved["items"][0]["query"], q);
    let page = sb.query(serde_json::from_value(q.clone())?)?;
    let group = &page["groups"][0];
    assert_eq!(group["count"], 2);
    assert_eq!(
        group["samples"][0]["data"],
        json!({"p":{"id":1,"type":"Unit","data":{"n":"A"}}})
    );
    assert_eq!(group["samples"][1]["data"], group["samples"][0]["data"]);
    let rows = sb.query(serde_json::from_value(
        json!({"class":"Unit","groups":["<Unit.parent[Unit].count"],"select":q["select"]}),
    )?)?;
    assert_eq!(rows["grouped"], false);
    assert_eq!(rows["items"][0]["data"], json!({"p":null}));
    for request in [
        r#"{"class":"Unit","filters":[{"field":"Unit.name","op":"eq","value":"a","value":"b"}]}"#,
        r#"{"class":"Unit","select":{"parent":{"field":"Unit.parent","select":{"__proto__":"Unit.name"}}}}"#,
        r#"{"class":"Unit","select":{"1":"Unit.name"}}"#,
        r#"{"class":"Unit","groups":["Unit.name"],"select":{"bad":"Unit.missing"}}"#,
        r#"{"class":"Unit","ids":["1"]}"#,
    ] {
        assert!(
            sb.validate_saved_query(request.as_bytes()).is_err(),
            "{request}"
        );
    }
    Ok(())
}

#[cfg(feature = "http")]
#[test]
fn http_requires_explicit_json_write_headers_and_preserves_order() -> Result<()> {
    use std::{
        io::{Read, Write},
        net::{Shutdown, TcpStream},
        time::Duration,
    };
    let dir = tempfile::tempdir()?;
    let store = SavedQueries::open(dir.path().join("saved"))?;
    let db = Database::memory(&INVENTORY)?;
    let api = db.read_api().with_prefix("/browse").with_saved(&store);
    let server = tiny_http::Server::http("127.0.0.1:0").map_err(anyhow::Error::from_boxed)?;
    let send = |method: &str, headers: &str, body: &str, status: u16| -> Result<String> {
        let timeout = Duration::from_secs(5);
        let mut client = TcpStream::connect(server.server_addr().to_ip().unwrap())?;
        client.set_read_timeout(Some(timeout))?;
        client.set_write_timeout(Some(timeout))?;
        write!(
            client,
            "{method} /browse/saved HTTP/1.0\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )?;
        client.shutdown(Shutdown::Write)?;
        api.respond(server.recv_timeout(timeout)?.expect("request"))?;
        let mut response = String::new();
        client.read_to_string(&mut response)?;
        let (meta, text) = response.split_once("\r\n\r\n").unwrap();
        assert!(meta.starts_with(&format!("HTTP/1.0 {status} ")), "{meta}");
        assert!(meta.contains("Cache-Control: no-store"));
        if status == 405 {
            assert!(meta.contains("Allow: GET, POST"));
        }
        if status != 200 {
            assert!(!text.contains("Example"));
        }
        Ok(text.to_owned())
    };
    let mime = "Content-Type: Application/JSON; charset=utf-8\r\n";
    let action = "X-Stuffbase-Action: saved\r\n";
    let valid = format!("{mime}{action}");
    send("PUT", "", "", 405)?;
    for headers in [
        "",
        mime,
        action,
        &format!("{action}Content-Type: text/plain\r\n"),
        &format!("{valid}Sec-Fetch-Site: cross-site\r\n"),
        &format!("{valid}{mime}"),
        &format!("{mime}X-Stuffbase-Action: other\r\n"),
    ] {
        send("POST", headers, SAVE, 403)?;
    }
    send("POST", &valid, &SAVE.replace("table", "invalid"), 422)?;
    send("POST", &valid, &with_view("null"), 422)?;
    assert_eq!(send("GET", "", "", 200)?, r#"{"items":[]}"#);
    let saved = send("POST", &valid, &with_view(VIEW), 200)?;
    assert!(saved.contains(r#""z":"Unit.name","a":"#));
    assert!(saved.contains(VIEW));
    assert_eq!(send("GET", "", "", 200)?, saved);
    send(
        "POST",
        &format!("{valid}Sec-Fetch-Site: same-origin\r\n"),
        r#"{"action":"delete","id":"1"}"#,
        200,
    )?;
    Ok(())
}

#[test]
fn explicit_mount_persists_raw_order_without_business_writes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("saved.db");
    let data = dir.path().join("data.db");
    drop(Database::create(&data, &INVENTORY)?);
    let db = Database::open_readonly(&data, &INVENTORY)?;
    assert!(db.request("GET", PATH, b"").is_err());
    assert!(db.request("POST", PATH, SAVE.as_bytes()).is_err());
    assert!(db.model().get("savedQueries").is_none());
    assert!(db
        .request("GET", "/api/model", b"")?
        .get("savedPresentation")
        .is_none());
    let saved = SavedQueries::open(&path)?;
    let api = db.read_api().with_saved(&saved).with_prefix("/browse/");
    let model = api.request("GET", "/browse/model", b"")?;
    assert_eq!(model["savedQueries"], true);
    assert_eq!(model["savedPresentation"], true);
    let route = "/browse/saved";
    assert!(api.request("GET", PATH, b"").is_err());
    assert!(api.request("GET", route, b"{}").is_err());
    assert!(api.request("POST", route, b"").is_err());
    assert!(api.request("DELETE", route, b"").is_err());
    assert_eq!(api.request("GET", route, b"")?, json!({"items":[]}));
    let bytes = api.request_json("POST", route, SAVE.as_bytes())?;
    let query = SAVE
        .split_once("\"query\":")
        .unwrap()
        .1
        .strip_suffix('}')
        .unwrap();
    assert!(std::str::from_utf8(&bytes)?.contains(query));
    drop(saved);
    let reopened = SavedQueries::open(&path)?;
    let api = db.read_api().with_saved(&reopened);
    assert_eq!(api.request_json("GET", PATH, b"")?, bytes);
    let list = api.request("GET", PATH, b"")?;
    assert_eq!(list["items"][0]["name"], "Example");
    assert!(list["items"][0].get("presentation").is_none());
    let id = list["items"][0]["id"].as_str().unwrap();
    let rename = json!({"action":"rename","name":"新名称","id":id});
    let updated = api.request("POST", PATH, &serde_json::to_vec(&rename)?)?;
    assert_eq!(updated["items"][0]["name"], "新名称");
    assert_eq!(updated["items"][0]["query"], list["items"][0]["query"]);
    let delete = serde_json::to_vec(&json!({"action":"delete","id":id}))?;
    assert_eq!(api.request("POST", PATH, &delete)?, json!({"items":[]}));
    assert!(api.request("POST", PATH, &delete).is_err());
    let other = Database::memory(&OTHER)?;
    assert!(other
        .read_api()
        .with_saved(&reopened)
        .request("GET", PATH, b"")
        .is_err());
    assert_ne!(
        api.request("POST", PATH, SAVE.as_bytes())?["items"][0]["id"],
        id
    );
    Ok(())
}

#[test]
fn presentation_coexists_with_plain_queries_and_keeps_raw_json() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("views");
    let db = Database::memory(&INVENTORY)?;
    let saved = SavedQueries::open(&path)?;
    let api = db.read_api().with_saved(&saved);
    let plain = api.request_json("POST", PATH, SAVE.as_bytes())?;
    let body = with_view(VIEW).replace(r#""y":"Unit.name""#, r#""\u0079" : "Unit.name""#);
    let query = body
        .split_once(r#""query":"#)
        .unwrap()
        .1
        .strip_suffix('}')
        .unwrap();
    let both = api.request_json("POST", PATH, body.as_bytes())?;
    drop(saved);

    let saved = SavedQueries::open(&path)?;
    let api = db.read_api().with_saved(&saved);
    assert_eq!(api.request_json("GET", PATH, b"")?, both);
    let renamed = api.request_json(
        "POST",
        PATH,
        br#"{"action":"rename","id":"2","name":"New"}"#,
    )?;
    let text = std::str::from_utf8(&renamed)?;
    assert!(text.contains(query));
    assert!(text.contains(VIEW));
    let items = &serde_json::from_slice::<serde_json::Value>(&renamed)?["items"];
    assert_eq!(
        items[0]["presentation"],
        serde_json::from_str::<serde_json::Value>(VIEW)?
    );
    assert_eq!(items[0]["query"], items[1]["query"]);
    assert!(items[1].get("presentation").is_none());
    assert_eq!(
        api.request_json("POST", PATH, br#"{"action":"delete","id":"2"}"#)?,
        plain
    );
    Ok(())
}

#[test]
fn presentation_is_strict_and_only_allowed_on_save() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = SavedQueries::open(dir.path().join("views"))?;
    let db = Database::memory(&INVENTORY)?;
    let api = db.read_api().with_saved(&store);
    let initial = api.request_json("POST", PATH, SAVE.as_bytes())?;
    for view in [
        "null",
        "{}",
        r#"[{"renderer":"a"}]"#,
        r#"{"record":null}"#,
        r#"{"record":{}}"#,
        r#"{"record":["a"]}"#,
        r#"{"rows":{"renderer":"a"}}"#,
        r#"{"group":{"renderer":"a","options":{}}}"#,
        r#"{"record":{"renderer":null}}"#,
        r#"{"record":{"renderer":1}}"#,
        r#"{"record":{"layout":"grid"}}"#,
        r#"{"record":{"fields":{"items":{"layout":"unknown"}}}}"#,
        r#"{"record":{"renderer":"a","fields":{}}}"#,
        r#"{"group":{"fields":null}}"#,
        r#"{"group":{"fields":[]}}"#,
        r#"{"group":{"fields":{"a":null}}}"#,
        r#"{"group":{"fields":{"a":{"fields":{"b":{}}}}}}"#,
        r#"{"group":{"renderer":"a"},"\u0067roup":{"renderer":"b"}}"#,
        r#"{"group":{"renderer":"a","renderer":"b"}}"#,
        r#"{"group":{"fields":{"a":{"renderer":"x"},"\u0061":{"renderer":"y"}}}}"#,
    ] {
        assert!(
            api.request("POST", PATH, with_view(view).as_bytes())
                .is_err(),
            "{view}"
        );
    }
    for renderer in [
        "",
        "A",
        "0x",
        "-x",
        "aA",
        "a/",
        "a\n",
        "a中",
        &"a".repeat(65),
    ] {
        let view = json!({"record":{"renderer":renderer}});
        assert!(
            api.request("POST", PATH, with_view(&view.to_string()).as_bytes())
                .is_err(),
            "{view}"
        );
    }
    for alias in [
        "",
        "  ",
        "a\n",
        "0",
        "123",
        "__proto__",
        "prototype",
        "constructor",
        "$serde_json::private::RawValue",
        &"字".repeat(43),
    ] {
        let view = json!({"record":{"fields":{(alias):{"renderer":"x"}}}});
        assert!(
            api.request("POST", PATH, with_view(&view.to_string()).as_bytes())
                .is_err(),
            "{view}"
        );
    }
    for body in [
        format!(r#"{{"action":"rename","id":"1","name":"Other","presentation":{VIEW}}}"#),
        format!(r#"{{"action":"delete","id":"1","presentation":{VIEW}}}"#),
        format!(r#"{{"\u0070resentation":{VIEW},{}"#, &with_view(VIEW)[1..]),
        SAVE.replace(r#""offset":40"#, &format!(r#""presentation":{VIEW}"#)),
        with_view(VIEW).replace(r#""offset":40"#, r#""offset":40,"offset":40"#),
    ] {
        assert!(
            api.request("POST", PATH, body.as_bytes()).is_err(),
            "{body}"
        );
    }
    let query = format!(r#"{{"class":"Unit","presentation":{VIEW}}}"#);
    assert!(api.request("POST", "/api/query", query.as_bytes()).is_err());
    assert_eq!(api.request_json("GET", PATH, b"")?, initial);
    Ok(())
}

#[test]
fn presentation_limits_include_both_roots_and_the_whole_request() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = SavedQueries::open(dir.path().join("views"))?;
    let db = Database::memory(&INVENTORY)?;
    let api = db.read_api().with_saved(&store);
    let save = |view: serde_json::Value| {
        api.request("POST", PATH, with_view(&view.to_string()).as_bytes())
    };
    let leaf = json!({"renderer":"a".repeat(64)});
    let mut nested = leaf.clone();
    for _ in 0..8 {
        nested = json!({"fields":{"x":nested}});
    }
    save(json!({"group":nested}))?;
    assert!(save(json!({"group":{"fields":{"x":nested}}})).is_err());

    let mut fields = json!({});
    for i in 0..254 {
        fields[format!("field{i}")] = leaf.clone();
    }
    save(json!({"record":{"fields":fields},"group":leaf}))?;
    fields["a".repeat(128)] = leaf.clone();
    assert!(save(json!({"record":{"fields":fields},"group":leaf})).is_err());
    save(json!({"record":{"fields":fields}}))?;

    let body = with_view(VIEW);
    let full = body.replacen(
        r#""record":"#,
        &format!(r#""record":{}"#, " ".repeat(65536 - body.len())),
        1,
    );
    assert_eq!(full.len(), 65536);
    let result = api.request_json("POST", PATH, full.as_bytes())?;
    assert!(api
        .request_json("POST", PATH, format!("{full} ").as_bytes())
        .is_err());
    assert_eq!(api.request_json("GET", PATH, b"")?, result);
    Ok(())
}

#[test]
fn invalid_changes_never_modify_the_store() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = SavedQueries::open(dir.path().join("queries"))?;
    let db = Database::memory(&INVENTORY)?;
    let api = db.read_api().with_saved(&store);
    let initial = api.request("POST", PATH, SAVE.as_bytes())?;
    for invalid in [
        r#"["delete","1"]"#,
        r#"{"action":"delete","id":1}"#,
        r#"{"action":"delete","id":"../queries"}"#,
        r#"{"action":"delete","id":"01"}"#,
        r#"{"action":"delete","id":"1","name":null}"#,
        r#"{"action":"rename","id":"1","name":"   "}"#,
        r#"{"action":"rename","id":"1","name":"x\ny"}"#,
        r#"{"action":"delete","id":"1","id":"1"}"#,
        r#"{"action":"delete","id":"1","query":null}"#,
    ] {
        assert!(
            api.request("POST", PATH, invalid.as_bytes()).is_err(),
            "{invalid}"
        );
    }
    for (from, to) in [
        ("table", "rows"),
        ("Example", &"n".repeat(101)),
        (
            r#""action":"save""#,
            r#""action":"save","\u0061ction":"save""#,
        ),
        (r#""action":"save""#, r#""action":"save","extra":true"#),
        (r#""offset":40"#, r#""offset":41"#),
        (r#""offset":40"#, r#""offset":40,"limit":40"#),
        (r#""offset":40"#, r#""offset":40,"offset":40"#),
        (
            r#""y":"Unit.name""#,
            r#""y":"Unit.name","\u0079":"Unit.name""#,
        ),
        ("Unit.name", "Unit.unknown"),
        ("Unit", "Other"),
        (r#""sort":[]"#, r#""sort":[["Unit.name","asc"]]"#),
    ] {
        assert!(
            api.request("POST", PATH, SAVE.replace(from, to).as_bytes())
                .is_err(),
            "{to}"
        );
    }
    assert!(api
        .request(
            "POST",
            PATH,
            format!("{SAVE}{}", " ".repeat(65536)).as_bytes()
        )
        .is_err());
    assert_eq!(api.request("GET", PATH, b"")?, initial);
    Ok(())
}

#[test]
fn concurrent_writers_share_capacity_and_never_lose_updates() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("saved");
    let stores = [SavedQueries::open(&path)?, SavedQueries::open(&path)?];
    std::thread::scope(|scope| -> Result<()> {
        let workers = stores.each_ref().map(|store| {
            scope.spawn(move || -> Result<()> {
                let db = Database::memory(&INVENTORY)?;
                for _ in 0..50 {
                    db.read_api()
                        .with_saved(store)
                        .request("POST", PATH, SAVE.as_bytes())?;
                }
                Ok(())
            })
        });
        for worker in workers {
            worker.join().unwrap()?;
        }
        Ok(())
    })?;
    let db = Database::memory(&INVENTORY)?;
    let api = db.read_api().with_saved(&stores[0]);
    assert!(api.request("POST", PATH, SAVE.as_bytes()).is_err());
    assert_eq!(
        api.request("GET", PATH, b"")?["items"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    Ok(())
}

#[test]
fn existing_files_and_sidecars_are_not_repurposed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for contents in [b"".as_slice(), b"unrelated"] {
        let file = tempfile::NamedTempFile::new_in(dir.path())?;
        fs::write(file.path(), contents)?;
        assert!(SavedQueries::open(file.path()).is_err());
        assert_eq!(fs::read(file.path())?, contents);
    }
    let other = dir.path().join("other");
    drop(Database::create(&other, &INVENTORY)?);
    let bytes = fs::read(&other)?;
    assert!(SavedQueries::open(&other).is_err());
    assert_eq!(fs::read(&other)?, bytes);
    let journal = dir.path().join("queries-journal");
    fs::write(&journal, "unrelated")?;
    assert!(SavedQueries::open(dir.path().join("queries")).is_err());
    assert_eq!(fs::read_to_string(journal)?, "unrelated");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let path = dir.path().join("private");
        drop(SavedQueries::open(&path)?);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o077, 0);
        let alias = dir.path().join("alias");
        symlink(&path, &alias)?;
        assert!(SavedQueries::open(alias).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(SavedQueries::open(path).is_err());
    }
    Ok(())
}
