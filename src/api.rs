//! Browser protocol, read-only by default. The host owns listening, authentication and
//! authorization. Mount only for clients allowed to read the entire database.

use crate::{database::load, validate, Database, SavedQueries};
use anyhow::{ensure, Context, Result};
use serde_json::Value;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectedGet {
    id: Value,
    select: crate::Select,
}

fn read_id(id: &Value) -> Result<i64> {
    let n = match id.as_str() {
        Some(text) => validate::decimal(text)?,
        None => id.as_i64().context("invalid ID")?,
    };
    ensure!(n > 0, "invalid ID");
    Ok(n)
}

/// A borrowed endpoint, mounted at `/api/` by default. Never writes business data.
pub struct ReadApi<'a, 's> {
    db: &'a Database<'s>,
    prefix: &'a str,
    saved: Option<&'a SavedQueries>,
}

impl<'s> Database<'s> {
    pub fn read_api(&self) -> ReadApi<'_, 's> {
        ReadApi {
            db: self,
            prefix: "/api",
            saved: None,
        }
    }

    /// Dispatch locally. Errors contain diagnostics; do not expose them to clients.
    pub fn request(&self, method: &str, path: &str, body: &[u8]) -> Result<Value> {
        self.read_api().request(method, path, body)
    }
}

#[derive(Clone, Copy)]
enum Route {
    Model,
    Query,
    Get,
    Saved,
}

impl Route {
    fn methods(self) -> &'static str {
        match self {
            Self::Model => "GET",
            Self::Query | Self::Get => "POST",
            Self::Saved => "GET, POST",
        }
    }

    fn accepts(self, method: &str) -> bool {
        self.methods().split(", ").any(|m| m == method)
    }
}

impl<'a, 's> ReadApi<'a, 's> {
    /// Replace `/api/` with a path such as `/browse/`. A trailing slash is optional.
    pub fn with_prefix(mut self, prefix: &'a str) -> Self {
        self.prefix = prefix.trim_end_matches('/');
        self
    }

    /// Enable `/saved` for authorized callers. The host must isolate stores by
    /// authorization scope and must not grant untrusted origins CORS access.
    pub fn with_saved(mut self, store: &'a SavedQueries) -> Self {
        self.saved = Some(store);
        self
    }

    fn route(&self, path: &str) -> Option<Route> {
        match path.strip_prefix(self.prefix)? {
            "/model" => Some(Route::Model),
            "/query" => Some(Route::Query),
            "/get" => Some(Route::Get),
            "/saved" if self.saved.is_some() => Some(Route::Saved),
            _ => None,
        }
    }

    /// Dispatch a trusted local request without HTTP header checks or error
    /// redaction. Use `request_json` to retain saved projection column order.
    pub fn request(&self, method: &str, path: &str, body: &[u8]) -> Result<Value> {
        let route = self.route(path).context("unsupported read request")?;
        ensure!(route.accepts(method), "unsupported read request");
        self.execute(route, method, body)
    }

    /// Like `request`, returning encoded JSON with original saved query key order.
    pub fn request_json(&self, method: &str, path: &str, body: &[u8]) -> Result<Vec<u8>> {
        if matches!(self.route(path), Some(Route::Saved)) {
            return self.saved_json(method, body);
        }
        Ok(serde_json::to_vec(&self.request(method, path, body)?)?)
    }

    fn saved_json(&self, method: &str, body: &[u8]) -> Result<Vec<u8>> {
        let change = match method {
            "GET" if body.is_empty() => None,
            "POST" => Some(body),
            _ => anyhow::bail!("invalid saved query request"),
        };
        self.saved
            .context("saved queries disabled")?
            .dispatch(self.db, change)
    }

    fn execute(&self, route: Route, method: &str, body: &[u8]) -> Result<Value> {
        match route {
            Route::Model => {
                ensure!(body.is_empty(), "unsupported read request");
                let mut model = self.db.model();
                if self.saved.is_some() {
                    model["savedQueries"] = true.into();
                    model["savedPresentation"] = true.into();
                }
                Ok(model)
            }
            Route::Saved => Ok(serde_json::from_slice(&self.saved_json(method, body)?)?),
            Route::Query => self.db.query(serde_json::from_slice(body)?),
            Route::Get if body.trim_ascii_start().starts_with(b"{") => {
                let SelectedGet { id, select } = serde_json::from_slice(body)?;
                self.db.get_selected(read_id(&id)?, &select)
            }
            Route::Get => {
                let mut items = Vec::new();
                self.each_item(body, |item| {
                    items.push(item);
                    Ok(())
                })?;
                Ok(Value::Array(items))
            }
        }
    }

    // One snapshot, preserving order and duplicates. HTTP can stop as soon as
    // the encoded batch exceeds its budget instead of retaining all the rows.
    fn each_item(&self, body: &[u8], mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
        let ids: Vec<Value> = serde_json::from_slice(body)?;
        ensure!(ids.len() <= 500, "too many IDs");
        let tx = self.db.db.unchecked_transaction()?;
        for id in ids {
            visit(load(&tx, self.db.schema, read_id(&id)?)?)?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(feature = "http")]
mod http {
    use super::{ReadApi, Route};
    use std::io::{self, Read, Write};
    use tiny_http::{Header, Request, Response};

    const INPUT: usize = 1 << 20;
    const OUTPUT: usize = 16 << 20;

    fn saved_headers(req: &Request) -> bool {
        let mut json = false;
        let mut action = false;
        for header in req.headers() {
            let value = header.value.as_str().trim();
            if header.field.equiv("Content-Type") {
                let mime = value.split_once(';').map_or(value, |(mime, _)| mime.trim());
                if json || !mime.eq_ignore_ascii_case("application/json") {
                    return false;
                }
                json = true;
            } else if header.field.equiv("X-Stuffbase-Action") {
                if action || value != "saved" {
                    return false;
                }
                action = true;
            } else if header.field.equiv("Sec-Fetch-Site")
                && !matches!(value, "same-origin" | "none")
            {
                return false;
            }
        }
        json && action
    }

    #[derive(Default)]
    struct Buffer(Vec<u8>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let n = bytes.len().min(OUTPUT - self.0.len());
            self.0.extend_from_slice(&bytes[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl ReadApi<'_, '_> {
        /// Respond to one authorized request. Limits the body to 1 MiB (64 KiB for `/saved`)
        /// and encoded response to 16 MiB. These are not query memory limits.
        /// Only transport failures are returned to the host.
        pub fn respond(&self, mut req: Request) -> io::Result<()> {
            let route = self.route(req.url());
            let (code, output) = match route {
                None => (404, br#"{"error":"not found"}"#.to_vec()),
                Some(r) if !r.accepts(req.method().as_str()) => {
                    (405, br#"{"error":"method not allowed"}"#.to_vec())
                }
                Some(r) => self.handle(r, &mut req),
            };
            let mut response = Response::from_data(output)
                .with_status_code(code)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
            if code == 405 {
                response.add_header(Header::from_bytes("Allow", route.unwrap().methods()).unwrap());
            }
            req.respond(response)
        }

        fn handle(&self, route: Route, req: &mut Request) -> (u16, Vec<u8>) {
            let limit = if matches!(route, Route::Saved) {
                if req.method().as_str() == "POST" && !saved_headers(req) {
                    return (403, br#"{"error":"forbidden"}"#.to_vec());
                }
                crate::saved::MAX_BODY
            } else {
                INPUT
            };
            let mut body = Vec::new();
            if req.body_length().is_some_and(|n| n > limit) {
                return (413, br#"{"error":"request too large"}"#.to_vec());
            }
            if req
                .as_reader()
                .take(limit as u64 + 1)
                .read_to_end(&mut body)
                .is_err()
            {
                return (400, br#"{"error":"invalid request"}"#.to_vec());
            }
            if body.len() > limit {
                return (413, br#"{"error":"request too large"}"#.to_vec());
            }
            let mut out = Buffer::default();
            match self.encode(route, req.method().as_str(), &body, &mut out) {
                Ok(()) => (200, out.0),
                Err(_) if out.0.len() == OUTPUT => {
                    (500, br#"{"error":"response too large"}"#.to_vec())
                }
                Err(_) => (422, br#"{"error":"invalid request"}"#.to_vec()),
            }
        }

        fn encode(
            &self,
            route: Route,
            method: &str,
            body: &[u8],
            out: &mut Buffer,
        ) -> anyhow::Result<()> {
            if matches!(route, Route::Saved) {
                out.write_all(&self.saved_json(method, body)?)?;
            } else if matches!(route, Route::Get) && !body.trim_ascii_start().starts_with(b"{") {
                out.write_all(b"[")?;
                self.each_item(body, |item| {
                    if out.0.len() > 1 {
                        out.write_all(b",")?;
                    }
                    serde_json::to_writer(&mut *out, &item)?;
                    Ok(())
                })?;
                out.write_all(b"]")?;
            } else {
                serde_json::to_writer(out, &self.execute(route, method, body)?)?;
            }
            Ok(())
        }
    }
}
