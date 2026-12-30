//! Optional host-owned bookmarks. Never open a path supplied by an API client.
use crate::{database::fingerprint, validate, Database};
use anyhow::{bail, ensure, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use std::{fs, io::ErrorKind, path::Path, sync::Mutex};

mod presentation;

const APP_ID: i64 = 0x53425131; // SBQ1
const VERSION: i64 = 1;
pub(crate) const MAX_BODY: usize = 64 * 1024;
const MAX_ITEMS: usize = 100;
const IDENTITY: &str = "CREATE TABLE identity (id INTEGER PRIMARY KEY CHECK(id=1), fingerprint BLOB NOT NULL CHECK(length(fingerprint)=32)) STRICT";
const QUERIES: &str = "CREATE TABLE queries (
    id INTEGER PRIMARY KEY AUTOINCREMENT CHECK(id>0),
    name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 100),
    query TEXT NOT NULL CHECK(length(CAST(query AS BLOB)) BETWEEN 1 AND 65536),
    layout TEXT NOT NULL CHECK(layout IN ('list','grid','table'))
) STRICT";

/// A separate SQLite store containing potentially sensitive query text.
/// Use a different file per authorization scope, in a trusted private directory
/// reserved for SQLite and its sidecars. A schema match is not authorization.
pub struct SavedQueries(Mutex<Connection>);

fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON")?;
    Ok(db)
}

// Initialize off-path so a failed create never leaves an ambiguous empty file.
fn create(path: &Path) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    {
        let mut db = connect(tmp.path())?;
        let tx = db.transaction()?;
        tx.execute(IDENTITY, [])?;
        tx.execute(QUERIES, [])?;
        tx.pragma_update(None, "application_id", APP_ID)?;
        tx.pragma_update(None, "user_version", VERSION)?;
        tx.commit()?;
    }
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(path) {
        Ok(_) => {
            #[cfg(unix)]
            fs::File::open(dir)?.sync_all()?;
        }
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => (), // concurrent creator
        Err(e) => return Err(e.error.into()),
    }
    Ok(())
}

impl SavedQueries {
    /// Create a private store or reopen a matching store. Never initialize an
    /// existing file. The first successful save binds it to the host schema.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        ensure!(
            path != Path::new(":memory:"),
            "expected a persistent store path"
        );
        for suffix in ["-journal", "-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            ensure!(
                matches!(fs::symlink_metadata(sidecar), Err(e) if e.kind() == ErrorKind::NotFound),
                "unexpected SQLite sidecar"
            );
        }
        if matches!(fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound) {
            create(path)?;
        }
        let metadata = fs::symlink_metadata(path)?;
        ensure!(metadata.is_file(), "expected regular saved queries file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                metadata.mode() & 0o077 == 0 && metadata.nlink() == 1,
                "expected private saved queries file"
            );
        }
        let db = connect(path)?;
        let pragma = |key| db.pragma_query_value(None, key, |r| r.get::<_, i64>(0));
        ensure!(
            pragma("application_id")? == APP_ID && pragma("user_version")? == VERSION,
            "unsupported saved queries file"
        );
        let valid: bool = db.query_row(
            "SELECT count(*)=2 AND sum(sql=?1)=1 AND sum(sql=?2)=1 FROM sqlite_schema WHERE name!='sqlite_sequence'",
            [IDENTITY, QUERIES], |r| r.get(0),
        )?;
        ensure!(valid, "invalid saved queries schema");
        Ok(Self(Mutex::new(db)))
    }

    pub(crate) fn dispatch(&self, db: &Database<'_>, body: Option<&[u8]>) -> Result<Vec<u8>> {
        let change = body.map(|bytes| Change::parse(db, bytes)).transpose()?;
        let schema = fingerprint(db.schema)?;
        let mut conn = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("store unavailable"))?;
        let tx = conn.transaction_with_behavior(if change.is_some() {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let stored: Option<Vec<u8>> = tx
            .query_row("SELECT fingerprint FROM identity WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(stored) = stored {
            ensure!(stored == schema, "saved queries schema mismatch");
        } else {
            let populated: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM queries)", [], |r| r.get(0))?;
            ensure!(!populated, "missing schema identity");
            if change.is_some() {
                tx.execute("INSERT INTO identity VALUES (1,?)", [schema])?;
            }
        }
        if let Some(change) = change {
            let changed = match change {
                Change::Save(name, query, layout) => tx.execute(
                    "INSERT INTO queries(name,query,layout) VALUES(?,?,?)",
                    params![name, query, layout],
                )?,
                Change::Delete(id) => tx.execute("DELETE FROM queries WHERE id=?", [id])?,
                Change::Rename(id, name) => {
                    tx.execute("UPDATE queries SET name=? WHERE id=?", params![name, id])?
                }
            };
            ensure!(changed == 1, "unknown saved query");
        }
        // Check capacity and encode the exact post-change snapshot before commit.
        let output = list(&tx)?;
        tx.commit()?;
        Ok(output)
    }
}

#[derive(Serialize)]
struct List {
    items: Vec<Item>,
}

#[derive(Serialize)]
struct Item {
    id: String,
    name: String,
    query: Box<RawValue>,
    layout: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    presentation: Option<Box<RawValue>>,
}

fn list(db: &Connection) -> Result<Vec<u8>> {
    let mut stmt = db.prepare("SELECT id,name,query,layout FROM queries ORDER BY id DESC")?;
    let mut rows = stmt.query([])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        ensure!(items.len() < MAX_ITEMS, "too many saved queries");
        let stored = row.get_ref(2)?.as_str()?;
        ensure!(stored.len() <= MAX_BODY, "saved query too large");
        // Original v1 rows are always query objects. Only views with metadata
        // use a private [query, presentation] pair in the same TEXT column.
        let (query, presentation) = if stored.starts_with('[') {
            let (query, presentation) =
                serde_json::from_str::<(Box<RawValue>, Box<RawValue>)>(stored)?;
            (query, Some(presentation))
        } else {
            (serde_json::from_str(stored)?, None)
        };
        items.push(Item {
            id: row.get::<_, i64>(0)?.to_string(),
            name: row.get(1)?,
            query,
            layout: row.get(3)?,
            presentation,
        });
    }
    Ok(serde_json::to_vec(&List { items })?)
}

// An absent key is different from a supplied null. Deriving a strict struct
// rejects duplicate envelope keys; keep the query raw for validation and order.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    action: String,
    #[serde(default, deserialize_with = "present")]
    id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    layout: Option<String>,
    #[serde(borrow, default, deserialize_with = "present")]
    query: Option<&'a RawValue>,
    #[serde(borrow, default, deserialize_with = "present")]
    presentation: Option<&'a RawValue>,
}

enum Change {
    Save(String, String, String),
    Delete(i64),
    Rename(i64, String),
}

fn name(raw: String) -> Result<String> {
    let name = raw.trim();
    ensure!(
        !raw.contains(char::is_control) && (1..=100).contains(&name.chars().count()),
        "invalid name"
    );
    Ok(name.to_owned())
}

impl Change {
    fn parse(db: &Database<'_>, body: &[u8]) -> Result<Self> {
        ensure!(
            body.len() <= MAX_BODY && body.trim_ascii_start().starts_with(b"{"),
            "expected saved query action"
        );
        let Envelope {
            action,
            id,
            name: title,
            layout,
            query,
            presentation,
        } = serde_json::from_slice(body)?;
        match (action.as_str(), id, title, layout, query, presentation) {
            ("save", None, Some(title), Some(layout), Some(query), presentation) => {
                ensure!(
                    matches!(layout.as_str(), "list" | "grid" | "table"),
                    "invalid layout"
                );
                db.validate_saved_query(query.get().as_bytes())?;
                let stored = if let Some(view) = presentation {
                    presentation::validate(view)?;
                    // Raw values keep nested order and the pair is always
                    // smaller than the original, size-checked save envelope.
                    serde_json::to_string(&(query, view))?
                } else {
                    query.get().to_owned()
                };
                Ok(Self::Save(name(title)?, stored, layout))
            }
            ("delete", Some(id), None, None, None, None) => {
                Ok(Self::Delete(validate::decimal(&id)?))
            }
            ("rename", Some(id), Some(title), None, None, None) => {
                Ok(Self::Rename(validate::decimal(&id)?, name(title)?))
            }
            _ => bail!("invalid saved query action"),
        }
    }
}
