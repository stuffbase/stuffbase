#[path = "../examples/workshop/schema.rs"]
mod workshop;

use anyhow::Result;
use serde_json::json;
use stuffbase::Database;

#[test]
fn mounted_paths_are_exact_and_read_only() -> Result<()> {
    let mut db = Database::memory(&workshop::WORKSHOP)?;
    workshop::seed(&mut db)?;
    let api = db.read_api().with_prefix("/browse/");
    assert_eq!(api.request("GET", "/browse/model", b"")?, db.model());
    assert_eq!(
        api.request("POST", "/browse/get", br#"[1,"1"]"#)?,
        json!([db.get(1)?, db.get(1)?])
    );
    assert_eq!(
        api.request("POST", "/browse/query", br#"{"class":"Tool"}"#)?["total"],
        2
    );
    for path in [
        "/api/model",
        "/browse/model/",
        "/browse/model?",
        "/browse2/model",
        "/browse/insert",
    ] {
        assert!(api.request("GET", path, b"").is_err());
    }
    assert!(api.request("GET", "/browse/model", b"{}").is_err());
    assert!(api
        .request("POST", "/browse/get", &serde_json::to_vec(&vec![1; 501])?)
        .is_err());
    Ok(())
}

#[cfg(feature = "http")]
#[test]
fn http_mount_rejects_invalid_requests_without_leaking_data() -> Result<()> {
    use std::{
        io::{Read, Write},
        net::{Shutdown, TcpStream},
        time::Duration,
    };
    let mut db = Database::memory(&workshop::WORKSHOP)?;
    workshop::seed(&mut db)?;
    let big = db.insert(&workshop::Loan {
        equipment: stuffbase::schema::Link::new(1),
        comment: "x".repeat(65536),
    })?;
    let api = db.read_api();
    let server = tiny_http::Server::http("127.0.0.1:0").map_err(anyhow::Error::from_boxed)?;
    let send = |method: &str, path: &str, body: &str, status: u16| -> Result<serde_json::Value> {
        let timeout = Duration::from_secs(5);
        let mut client = TcpStream::connect(server.server_addr().to_ip().unwrap())?;
        client.set_read_timeout(Some(timeout))?;
        client.set_write_timeout(Some(timeout))?;
        let response = std::thread::scope(|scope| -> Result<String> {
            let reader = scope.spawn(move || -> Result<String> {
                write!(
                    client,
                    "{method} {path} HTTP/1.0\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )?;
                client.shutdown(Shutdown::Write)?;
                let mut response = String::new();
                client.read_to_string(&mut response)?;
                Ok(response)
            });
            api.respond(server.recv_timeout(timeout)?.expect("request"))?;
            reader.join().unwrap()
        })?;
        let (headers, data) = response.split_once("\r\n\r\n").unwrap();
        assert!(
            headers.starts_with(&format!("HTTP/1.0 {status} ")),
            "{headers}"
        );
        assert!(headers.contains("Cache-Control: no-store"));
        assert!(headers.contains("Content-Type: application/json"));
        if status == 405 {
            assert!(headers.contains("Allow: POST"));
        }
        Ok(serde_json::from_str(data)?)
    };
    assert_eq!(send("GET", "/api/model", "", 200)?, db.model());
    assert_eq!(
        send("POST", "/api/get", "[2,1]", 200)?,
        json!([db.get(2)?, db.get(1)?])
    );
    assert_eq!(send("POST", "/api/get", "[]", 200)?, json!([]));
    let selected = send(
        "POST",
        "/api/get",
        r#"{"id":"5","select":{"n":"<Asset.owner[Tool].count","tools":{"field":"<Asset.owner[Tool]","limit":1,"select":{"sn":"Asset.serial"}}}}"#,
        200,
    )?;
    assert_eq!(selected["data"]["n"], 2);
    assert_eq!(
        selected["data"]["tools"]["items"][0]["data"],
        json!({"sn":"T-01"})
    );
    assert_eq!(selected["data"]["tools"]["more"], true);
    assert_eq!(
        send(
            "POST",
            "/api/get",
            r#"{"id":5,"select":{"secret":"Unknown.field"}}"#,
            422
        )?,
        json!({"error":"invalid request"})
    );
    send("GET", "/api/query", "", 405)?;
    send("POST", "/api/insert", "{}", 404)?;
    send("POST", "/api/get", &" ".repeat(1_048_577), 413)?;
    assert_eq!(
        send("POST", "/api/get", "[1,999]", 422)?,
        json!({"error":"invalid request"})
    );
    assert_eq!(
        send(
            "POST",
            "/api/get",
            &serde_json::to_string(&vec![big; 256])?,
            500
        )?,
        json!({"error":"response too large"})
    );
    Ok(())
}
