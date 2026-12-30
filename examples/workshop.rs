//! Loopback-only demonstration host. Never opens any user-supplied database.
#[path = "workshop/schema.rs"]
mod workshop;
use std::io::Write;
use std::path::{Path, PathBuf};
use stuffbase::{Database, SavedQueries};
use tiny_http::{Response, Server};

// Serve only the explorer's runtime files. No directory listing, arbitrary
// path concatenation, filesystem writes or external network requests.
fn asset(root: &Path, path: &str) -> Option<(&'static str, String)> {
    let name = match path {
        "/" | "/index.html" => "index.html",
        "/select.js" | "/select.css" | "/saved.js" | "/saved.css" | "/table.js" | "/table.css"
        | "/fields.js" | "/relations.js" | "/explorer.js" | "/navigation.js" | "/browse.js"
        | "/render.js" | "/state.js" | "/cards.js" | "/buckets.js" | "/shell.js" | "/format.js"
        | "/start.js" | "/presentation.js" | "/style.css" | "/library.css" | "/cards.css"
        | "/buckets.css" => &path[1..],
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
    // Only this demo opts in automatically, with temporary state by default.
    // A real host must choose a separate private file per authorization scope.
    let temp = tempfile::tempdir()?;
    let saved = SavedQueries::open(
        std::env::var_os("STUFFBASE_DEMO_SAVED")
            .map(PathBuf::from)
            .unwrap_or_else(|| temp.path().join("queries.sqlite")),
    )?;
    let api = db.read_api().with_saved(&saved);
    println!("http://{host}");
    for req in server.incoming_requests() {
        if !req
            .headers()
            .iter()
            .any(|h| h.field.equiv("Host") && h.value.as_str() == host)
            || req
                .headers()
                .iter()
                .any(|h| h.field.equiv("Origin") && h.value.as_str() != format!("http://{host}"))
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
                // A browser can open more parallel module requests than the
                // demo's initial worker pool. Release idle connections instead
                // of leaving a queued asset waiting behind a keep-alive read.
                let mut out = req.into_writer();
                let _ = write!(out,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nContent-Security-Policy: default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'\r\n\r\n{content}",content.len());
                let _ = out.flush();
                continue;
            }
        }
        let _ = req.respond(Response::empty(404));
    }
    Ok(())
}
