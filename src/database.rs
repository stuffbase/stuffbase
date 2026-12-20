use crate::schema::{Kind, Named, Schema};
use crate::{query, storage, validate, Query};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};

const FORMAT: i64 = 2;
const APP_ID: i64 = 0x54444231; // TDB1

// A mismatch must not silently reinterpret an existing database. Persist a
// compatibility fingerprint only; model discovery always uses the host schema.
pub(crate) fn fingerprint(schema: &Schema) -> Result<Vec<u8>> {
    let mut hash = Sha256::new();
    hash.update(b"stuffbase-format-2\0");
    let mut descriptor = schema.descriptor();
    descriptor.sort_all_objects();
    hash.update(serde_json::to_vec(&descriptor)?);
    Ok(hash.finalize().to_vec())
}

fn all_ids(db: &Connection) -> Result<Vec<i64>> {
    let mut stmt = db.prepare_cached("SELECT id FROM entities ORDER BY id")?;
    let rows = stmt.query_map([], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Default standalone SQLite mapping. An application with an existing layout
/// can instead supply adapters to the same `storage` and `query` modules.
pub struct Database<'s> {
    pub(crate) db: Connection,
    pub(crate) schema: &'s Schema,
}

/// A bounded write capability. Propagate an error from the transaction closure
/// to roll back every operation, including checks performed by the caller.
pub struct Writer<'a, 'conn> {
    db: &'a mut rusqlite::Transaction<'conn>,
    schema: &'a Schema,
}

fn ensure_new_file(path: &Path) -> Result<()> {
    for suffix in ["", "-journal", "-shm", "-wal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        ensure!(
            matches!(std::fs::symlink_metadata(sidecar),Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "destination or SQLite sidecar exists"
        );
    }
    Ok(())
}

fn setup(db: &Connection) -> Result<()> {
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
    ensure!(
        db.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))?,
        "foreign keys disabled"
    );
    Ok(())
}

fn check_type<T: Named>(schema: &Schema) -> Result<()> {
    let def = schema.get(T::NAME).context("unknown type")?;
    ensure!(
        def.kind == Kind::Entity
            && T::KIND == Kind::Entity
            && def
                .fields
                .iter()
                .map(|f| (f.name, f.shape))
                .eq(T::DEFINITION.fields.iter().map(|f| (f.name, f.shape))),
        "incompatible type {}",
        T::NAME
    );
    Ok(())
}

pub(crate) fn load(db: &Connection, schema: &Schema, id: i64) -> Result<Value> {
    let name: String = db
        .prepare_cached("SELECT kind FROM entities WHERE id=?")?
        .query_row([id], |r| r.get(0))
        .context("record not found")?;
    ensure!(
        schema.get(&name).is_some_and(|d| d.kind == Kind::Entity),
        "invalid stored type"
    );
    let data = storage::read(db, schema, id, &name)?;
    Ok(json!({"id": id, "type": name, "data": data}))
}

impl<'s> Database<'s> {
    fn initialize(mut db: Connection, schema: &'s Schema) -> Result<Self> {
        setup(&db)?;
        schema.check().map_err(anyhow::Error::msg)?;
        let tx = db.transaction()?;
        tx.execute_batch(&storage::ddl(schema)?)?;
        tx.execute_batch("CREATE TABLE schema_identity (id INTEGER PRIMARY KEY CHECK(id=1), fingerprint BLOB NOT NULL CHECK(length(fingerprint)=32)) STRICT;")?;
        tx.execute(
            "INSERT INTO schema_identity VALUES (1,?)",
            [fingerprint(schema)?],
        )?;
        tx.pragma_update(None, "application_id", APP_ID)?;
        tx.pragma_update(None, "user_version", FORMAT)?;
        tx.commit()?;
        Ok(Self { db, schema })
    }

    pub fn memory(schema: &'s Schema) -> Result<Self> {
        Self::initialize(Connection::open_in_memory()?, schema)
    }

    /// Create a new file only. An existing file is never truncated or migrated.
    pub fn create(path: impl AsRef<Path>, schema: &'s Schema) -> Result<Self> {
        let path = path.as_ref();
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        ensure_new_file(path)?;
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        drop(Self::initialize(Connection::open(tmp.path())?, schema)?);
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(path).map_err(|e| e.error)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Self::open(path, schema)
    }

    pub fn open(path: impl AsRef<Path>, schema: &'s Schema) -> Result<Self> {
        Self::open_mode(path.as_ref(), schema, OpenFlags::SQLITE_OPEN_READ_WRITE)
    }

    pub fn open_readonly(path: impl AsRef<Path>, schema: &'s Schema) -> Result<Self> {
        Self::open_mode(path.as_ref(), schema, OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    fn open_mode(path: &Path, schema: &'s Schema, flags: OpenFlags) -> Result<Self> {
        schema.check().map_err(anyhow::Error::msg)?;
        let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        setup(&db)?;
        let pragma = |key| db.pragma_query_value(None, key, |r| r.get::<_, i64>(0));
        ensure!(
            pragma("application_id")? == APP_ID && pragma("user_version")? == FORMAT,
            "unsupported database format"
        );
        let stored: Vec<u8> = db.query_row(
            "SELECT fingerprint FROM schema_identity WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        ensure!(stored == fingerprint(schema)?, "database schema mismatch");
        Ok(Self { db, schema })
    }

    pub fn transaction<R>(
        &mut self,
        action: impl FnOnce(&mut Writer<'_, '_>) -> Result<R>,
    ) -> Result<R> {
        let mut tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let output = action(&mut Writer {
            db: &mut tx,
            schema: self.schema,
        })?;
        tx.commit()?;
        Ok(output)
    }

    pub fn insert<T: Named + Serialize>(&mut self, value: &T) -> Result<i64> {
        self.transaction(|w| w.insert(value))
    }

    pub fn replace<T: Named + Serialize>(&mut self, id: i64, value: &T) -> Result<()> {
        self.transaction(|w| w.replace(id, value))
    }

    pub fn get(&self, id: i64) -> Result<Value> {
        let tx = self.db.unchecked_transaction()?;
        let item = load(&tx, self.schema, id)?;
        tx.commit()?;
        Ok(item)
    }

    /// Select fields and related objects on a single consistent snapshot.
    pub fn get_selected(&self, id: i64, select: &crate::Select) -> Result<Value> {
        let tx = self.db.unchecked_transaction()?;
        let item = select.one(&Reader(self.schema), &tx, id)?;
        tx.commit()?;
        Ok(item)
    }

    pub fn read<T: Named + DeserializeOwned>(&self, id: i64) -> Result<T> {
        check_type::<T>(self.schema)?;
        let mut item = self.get(id)?;
        ensure!(item["type"] == T::NAME, "unexpected record type");
        Ok(serde_json::from_value(item["data"].take())?)
    }

    pub fn backlinks(&self, id: i64) -> Result<Vec<i64>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT DISTINCT owner_id FROM refs WHERE target_id=? ORDER BY owner_id",
        )?;
        let rows = stmt.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn model(&self) -> Value {
        query::class_model(&Reader(self.schema))
    }

    /// Validate a replayable browser query without reading any user records.
    pub fn validate_saved_query(&self, bytes: &[u8]) -> Result<()> {
        query::validate_saved(&Reader(self.schema), &self.db, bytes)
    }

    pub fn ids(&self) -> Result<Vec<i64>> {
        all_ids(&self.db)
    }

    /// Check the SQLite file, its foreign keys and the expected physical layout.
    pub fn verify(&self) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let integrity: String = tx.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        ensure!(integrity == "ok", "database integrity check failed");
        ensure!(
            !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
            "invalid foreign key"
        );
        fn layout(conn: &Connection) -> Result<Vec<(String, String)>> {
            let mut statement = conn.prepare(
                "SELECT name,sql FROM sqlite_schema
                 WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*' ORDER BY name",
            )?;
            let rows = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        }
        let expected = Self::memory(self.schema)?;
        ensure!(
            layout(&tx)? == layout(&expected.db)?,
            "unexpected storage layout"
        );
        tx.commit()?;
        Ok(())
    }

    /// Produce a self-contained snapshot without ever overwriting the target.
    pub fn snapshot(&self, destination: impl AsRef<Path>) -> Result<()> {
        let path = destination.as_ref();
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        ensure_new_file(path)?;
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        self.db.backup(rusqlite::MAIN_DB, tmp.path(), None)?;
        Self::open_readonly(tmp.path(), self.schema)?.verify()?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(path).map_err(|e| e.error)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub fn query(&self, query: Query) -> Result<Value> {
        query::execute(&Reader(self.schema), &self.db, query)
    }
}

impl Writer<'_, '_> {
    pub fn ids(&self) -> Result<Vec<i64>> {
        all_ids(self.db)
    }

    pub fn query(&self, query: Query) -> Result<Value> {
        query::in_transaction(&Reader(self.schema), self.db, query)
    }

    /// Import with a preassigned ID, for graphs with forward references or
    /// external snapshots. This is insert-only; the normal FK checks apply.
    pub fn insert_at(&mut self, id: i64, kind: &str, data: &Value) -> Result<()> {
        ensure!(id > 0, "expected positive ID");
        let data = validate::entity(self.schema, kind, data)?;
        let tx = self.db.savepoint()?;
        tx.execute("INSERT INTO entities(id,kind) VALUES(?,?)", (id, kind))?;
        storage::write(&tx, self.schema, id, kind, &data, false)?;
        tx.commit()?;
        Ok(())
    }
    pub fn insert<T: Named + Serialize>(&mut self, value: &T) -> Result<i64> {
        check_type::<T>(self.schema)?;
        self.insert_data(T::NAME, &serde_json::to_value(value)?)
    }

    pub fn insert_data(&mut self, kind: &str, data: &Value) -> Result<i64> {
        let data = validate::entity(self.schema, kind, data)?;
        let tx = self.db.savepoint()?;
        let id = tx
            .prepare_cached("INSERT INTO entities(kind) VALUES(?)")?
            .insert([kind])?;
        storage::write(&tx, self.schema, id, kind, &data, false)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn get(&self, id: i64) -> Result<Value> {
        load(self.db, self.schema, id)
    }

    pub fn get_selected(&self, id: i64, select: &crate::Select) -> Result<Value> {
        select.one(&Reader(self.schema), self.db, id)
    }

    pub fn replace<T: Named + Serialize>(&mut self, id: i64, value: &T) -> Result<()> {
        check_type::<T>(self.schema)?;
        self.replace_data(id, T::NAME, &serde_json::to_value(value)?)
    }

    pub fn replace_data(&mut self, id: i64, kind: &str, data: &Value) -> Result<()> {
        let data = validate::entity(self.schema, kind, data)?;
        let tx = self.db.savepoint()?;
        ensure!(
            tx.prepare_cached("SELECT 1 FROM entities WHERE id=? AND kind=?")?
                .exists((id, kind))?,
            "unknown ID or incompatible type"
        );
        storage::write(&tx, self.schema, id, kind, &data, true)?;
        tx.commit()?;
        Ok(())
    }
}

struct Reader<'s>(&'s Schema);
impl storage::Adapter for Reader<'_> {}
impl query::Adapter for Reader<'_> {
    fn schema(&self) -> &Schema {
        self.0
    }
    fn load(&self, db: &Connection, id: i64, links: &mut BTreeSet<i64>) -> Result<Value> {
        for row in db
            .prepare_cached("SELECT target_id FROM refs WHERE owner_id=?")?
            .query_map([id], |r| r.get::<_, i64>(0))?
        {
            links.insert(row?);
        }
        load(db, self.0, id)
    }
}
