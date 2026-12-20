//! Read-only browser protocol. The host owns listening, authentication and
//! authorization. Mount only for clients allowed to read the entire database.

use crate::{database::load, validate, Database};
use anyhow::{ensure, Context, Result};
use serde_json::Value;

/// A borrowed read-only endpoint, mounted at `/api/` by default.
pub struct ReadApi<'a, 's> {
    db: &'a Database<'s>,
    prefix: &'a str,
}

impl<'s> Database<'s> {
    pub fn read_api(&self) -> ReadApi<'_, 's> {
        ReadApi {
            db: self,
            prefix: "/api",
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
}

impl Route {
    fn method(self) -> &'static str {
        match self {
            Self::Model => "GET",
            Self::Query | Self::Get => "POST",
        }
    }
}

impl<'a, 's> ReadApi<'a, 's> {
    /// Replace `/api/` with a path such as `/browse/`. A trailing slash is optional.
    pub fn with_prefix(mut self, prefix: &'a str) -> Self {
        self.prefix = prefix.trim_end_matches('/');
        self
    }

    fn route(&self, path: &str) -> Option<Route> {
        match path.strip_prefix(self.prefix)? {
            "/model" => Some(Route::Model),
            "/query" => Some(Route::Query),
            "/get" => Some(Route::Get),
            _ => None,
        }
    }

    /// Dispatch without HTTP framing, byte limits or error redaction.
    pub fn request(&self, method: &str, path: &str, body: &[u8]) -> Result<Value> {
        let route = self.route(path).context("unsupported read request")?;
        ensure!(method == route.method(), "unsupported read request");
        self.execute(route, body)
    }

    fn execute(&self, route: Route, body: &[u8]) -> Result<Value> {
        match route {
            Route::Model => {
                ensure!(body.is_empty(), "unsupported read request");
                Ok(self.db.model())
            }
            Route::Query => self.db.query(serde_json::from_slice(body)?),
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
            let n = match id.as_str() {
                Some(text) => validate::decimal(text)?,
                None => id.as_i64().context("invalid ID")?,
            };
            ensure!(n > 0, "invalid ID");
            visit(load(&tx, self.db.schema, n)?)?;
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
        /// Respond to one authorized request. Limits the request body to 1 MiB
        /// and encoded response to 16 MiB. These are not query memory limits.
        /// Only transport failures are returned to the host.
        pub fn respond(&self, mut req: Request) -> io::Result<()> {
            let route = self.route(req.url());
            let (code, output) = match route {
                None => (404, br#"{"error":"not found"}"#.to_vec()),
                Some(r) if req.method().as_str() != r.method() => {
                    (405, br#"{"error":"method not allowed"}"#.to_vec())
                }
                Some(r) => self.handle(r, &mut req),
            };
            let mut response = Response::from_data(output)
                .with_status_code(code)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
            if code == 405 {
                response.add_header(Header::from_bytes("Allow", route.unwrap().method()).unwrap());
            }
            req.respond(response)
        }

        fn handle(&self, route: Route, req: &mut Request) -> (u16, Vec<u8>) {
            let mut body = Vec::new();
            if req.body_length().is_some_and(|n| n > INPUT) {
                return (413, br#"{"error":"request too large"}"#.to_vec());
            }
            if req
                .as_reader()
                .take(INPUT as u64 + 1)
                .read_to_end(&mut body)
                .is_err()
            {
                return (400, br#"{"error":"invalid request"}"#.to_vec());
            }
            if body.len() > INPUT {
                return (413, br#"{"error":"request too large"}"#.to_vec());
            }
            let mut out = Buffer::default();
            match self.encode(route, &body, &mut out) {
                Ok(()) => (200, out.0),
                Err(_) if out.0.len() == OUTPUT => {
                    (500, br#"{"error":"response too large"}"#.to_vec())
                }
                Err(_) => (422, br#"{"error":"invalid request"}"#.to_vec()),
            }
        }

        fn encode(&self, route: Route, body: &[u8], out: &mut Buffer) -> anyhow::Result<()> {
            if let Route::Get = route {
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
                serde_json::to_writer(out, &self.execute(route, body)?)?;
            }
            Ok(())
        }
    }
}
