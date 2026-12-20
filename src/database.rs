use crate::schema::{Kind, Named, Schema};
use crate::{query, storage, validate, Query};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path};

const FORMAT: i64 = 1;
const APP_ID: i64 = 0x54444231; // TDB1

/// Default standalone SQLite mapping. An application with an existing layout
/// can instead supply adapters to the same `storage` and `query` modules.
pub struct Database<'s> {
    db: Connection,
    schema: &'s Schema,
}

/// A bounded write capability. Propagate an error from the transaction closure
/// to roll back every operation, including checks performed by the caller.
pub struct Writer<'a, 'conn> {
    db: &'a mut rusqlite::Transaction<'conn>,
    schema: &'a Schema,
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

fn load(db: &Connection, schema: &Schema, id: i64) -> Result<Value> {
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
        tx.execute_batch("CREATE TABLE schema_identity (id INTEGER PRIMARY KEY CHECK(id=1), descriptor TEXT NOT NULL) STRICT;")?;
        tx.execute(
            "INSERT INTO schema_identity VALUES (1,?)",
            [schema.descriptor().to_string()],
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
        for suffix in ["-journal", "-shm", "-wal"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            ensure!(
                matches!(std::fs::symlink_metadata(sidecar),Err(e) if e.kind() == std::io::ErrorKind::NotFound),
                "SQLite sidecar exists"
            );
        }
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
        let descriptor: String = db.query_row(
            "SELECT descriptor FROM schema_identity WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            serde_json::from_str::<Value>(&descriptor)? == schema.descriptor(),
            "database schema mismatch"
        );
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
        query::class_model(self)
    }

    pub fn query(&self, query: Query) -> Result<Value> {
        query::execute(self, &self.db, query)
    }

    /// The three read-only routes used by the browser. The host owns transport,
    /// request/response limits, access control and error redaction.
    pub fn request(&self, method: &str, path: &str, body: &[u8]) -> Result<Value> {
        match (method, path) {
            ("GET", "/api/model") if body.is_empty() => Ok(self.model()),
            ("POST", "/api/query") => self.query(serde_json::from_slice(body)?),
            ("POST", "/api/get") => {
                let ids: Vec<Value> = serde_json::from_slice(body)?;
                ensure!(ids.len() <= 500, "too many IDs");
                let tx = self.db.unchecked_transaction()?;
                let mut items = Vec::with_capacity(ids.len());
                for id in ids {
                    let n = match id.as_str() {
                        Some(text) => validate::decimal(text)?,
                        None => id.as_i64().context("invalid ID")?,
                    };
                    ensure!(n > 0, "invalid ID");
                    items.push(load(&tx, self.schema, n)?);
                }
                tx.commit()?;
                Ok(Value::Array(items))
            }
            _ => anyhow::bail!("unsupported read request"),
        }
    }
}

impl Writer<'_, '_> {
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

impl storage::Adapter for Database<'_> {}
impl query::Adapter for Database<'_> {
    fn schema(&self) -> &Schema {
        self.schema
    }
    fn load(&self, db: &Connection, id: i64, links: &mut BTreeSet<i64>) -> Result<Value> {
        for row in db
            .prepare_cached("SELECT target_id FROM refs WHERE owner_id=?")?
            .query_map([id], |r| r.get::<_, i64>(0))?
        {
            links.insert(row?);
        }
        load(db, self.schema, id)
    }
}
