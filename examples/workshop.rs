//! Loopback-only demonstration host. Never opens any user-supplied database.
#[path = "workshop/schema.rs"]
mod workshop;
use std::path::{Path, PathBuf};
use stuffbase::Database;
use tiny_http::{Header, Response, Server};

// Serve only the explorer's runtime files. No directory listing, arbitrary
// path concatenation, filesystem writes or external network requests.
fn asset(root: &Path, path: &str) -> Option<(&'static str, String)> {
    let name = match path {
        "/" | "/index.html" => "index.html",
        "/explorer.js" | "/navigation.js" | "/browse.js" | "/render.js" | "/state.js"
        | "/cards.js" | "/buckets.js" | "/shell.js" | "/format.js" | "/start.js" | "/style.css"
        | "/library.css" | "/cards.css" | "/buckets.css" => &path[1..],
        _ => return None,
    };
    let mime = if name.ends_with(".js") {
        "text/javascript"
    } else if name.ends_with(".css") {
        "text/css"
    } else {
        "text/html"
    };
    let file = root.join(name);
    if !file.symlink_metadata().ok()?.is_file() {
        return None;
    }
    Some((mime, std::fs::read_to_string(file).ok()?))
}

fn main() -> anyhow::Result<()> {
    let root = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../stuffbase-web/public")
        });
    let ui = root.join("index.html").is_file();
    if !ui {
        eprintln!("API only. To add the UI, clone stuffbase-web alongside stuffbase or pass a public/ directory. Try GET /api/model.");
    }
    let mut db = Database::memory(&workshop::WORKSHOP)?;
    workshop::seed(&mut db)?;
    let server = Server::http("127.0.0.1:0").map_err(anyhow::Error::from_boxed)?;
    let host = server.server_addr().to_string();
    println!("http://{host}");
    let api = db.read_api();
    for req in server.incoming_requests() {
        if !req
            .headers()
            .iter()
            .any(|h| h.field.equiv("Host") && h.value.as_str() == host)
        {
            let _ = req.respond(Response::empty(403));
            continue;
        }
        if req.url().starts_with("/api/") {
            let _ = api.respond(req);
            continue;
        }
        if req.method().as_str() == "GET" {
            if let Some((mime, content)) = asset(&root, req.url()) {
                let _ = req.respond(Response::from_string(content)
                    .with_header(Header::from_bytes("Content-Type",format!("{mime}; charset=utf-8")).unwrap())
                    .with_header(Header::from_bytes("Content-Security-Policy","default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'").unwrap()));
                continue;
            }
        }
        let _ = req.respond(Response::empty(404));
    }
    Ok(())
}
