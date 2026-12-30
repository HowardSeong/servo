/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use log::{info, warn};
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use rusqlite::types::Value;
use rusqlite::{Connection, Error, OptionalExtension, params, params_from_iter};
use servo_base::threadpool::ThreadPool;
use storage_traits::indexeddb::{
    AsyncOperation, AsyncReadOnlyOperation, AsyncReadWriteOperation, AsyncSchemaOperation,
    BackendError, CreateObjectResult, IndexReadKind, IndexResult, IndexedDBIndex,
    IndexedDBKeyRange, IndexedDBKeyType, IndexedDBRecord, IndexedDBTxnMode, KeyPath, PutItemResult,
};

use crate::indexeddb::IndexedDBDescription;
use crate::indexeddb::engines::{KvsEngine, KvsTransaction};
use crate::shared::{DB_INIT_PRAGMAS, DB_PRAGMAS};

mod create;
mod database_model;
mod encoding;
mod object_data_model;
mod object_store_index_model;
mod object_store_model;

/// Returns the SQL condition for the records of a store which are in `range`,
/// and its parameters.
fn range_to_condition(store_id: i32, range: IndexedDBKeyRange) -> (String, Vec<Value>) {
    key_condition("object_store_id", store_id.into(), "key", range)
}

fn key_condition(
    id_column: &str,
    id: i64,
    column: &str,
    range: IndexedDBKeyRange,
) -> (String, Vec<Value>) {
    let mut condition = format!("{id_column} = ?");
    let mut params = vec![Value::from(id)];
    let mut and_key = |operator: &str, key: &IndexedDBKeyType| {
        condition.push_str(&format!(" AND {column} {operator} ?"));
        params.push(Value::from(encoding::serialize(key)));
    };

    // Special case for optimization
    if let Some(singleton) = range.as_singleton() {
        and_key("=", singleton);
        return (condition, params);
    }
    if let Some(lower) = &range.lower {
        and_key(if range.lower_open { ">" } else { ">=" }, lower);
    }
    if let Some(upper) = &range.upper {
        and_key(if range.upper_open { "<" } else { "<=" }, upper);
    }
    (condition, params)
}

// One-entry metadata caches live only for a single read-only SQLite snapshot.
// A version change or a write can change both index membership and pending keys.
#[derive(Default)]
struct ReadSnapshot {
    store: Option<object_store_model::Model>,
    index: Option<IndexMetadata>,
}

struct IndexMetadata {
    store_id: i32,
    name: Vec<u16>,
    id: i64,
    unique: bool,
    pending: bool,
}

pub struct SqliteEngine {
    db_path: PathBuf,
    connection: Connection,
    idle_worker: Arc<Mutex<Option<Connection>>>,
    writer: Option<Arc<Mutex<Option<Connection>>>>,
    read_pool: Arc<ThreadPool>,
    write_pool: Arc<ThreadPool>,
    created_db_path: bool,
}

impl SqliteEngine {
    fn object_store_by_name(
        connection: &Connection,
        store_name: &str,
    ) -> Result<object_store_model::Model, Error> {
        connection
            .prepare_cached("SELECT * FROM object_store WHERE name = ?")?
            .query_row(params![store_name], |row| object_store_model::Model::try_from(row))
    }

    // TODO: intake dual pools
    pub fn new(
        path: PathBuf,
        created: bool,
        db_info: &IndexedDBDescription,
        pool: Arc<ThreadPool>,
    ) -> Result<Self, Error> {
        let db_path = path.join("indexeddb.sqlite");
        let connection = Self::init_db(&db_path, db_info)?;
        create::install_index_cleanup(&connection)?;

        for stmt in DB_PRAGMAS {
            // TODO: Handle errors properly
            let _ = connection.execute(stmt, ());
        }

        Ok(Self {
            connection,
            db_path,
            idle_worker: Arc::default(),
            writer: None,
            read_pool: pool.clone(),
            write_pool: pool,
            created_db_path: created,
        })
    }

    /// Returns whether the physical db was created as part of `new`.
    pub(crate) fn created_db_path(&self) -> bool {
        self.created_db_path
    }

    fn init_db(path: &Path, db_info: &IndexedDBDescription) -> Result<Connection, Error> {
        let connection = Connection::open(path)?;
        if connection.table_exists(None, "database")? {
            // Database already exists, no need to initialize
            return Ok(connection);
        }
        info!("Initializing indexeddb database at {:?}", path);
        for stmt in DB_INIT_PRAGMAS {
            // FIXME(arihant2math): this fails occasionally
            let _ = connection.execute(stmt, ());
        }
        create::create_tables(&connection)?;
        // From https://w3c.github.io/IndexedDB/#database-version:
        // "When a database is first created, its version is 0 (zero)."
        connection.execute(
            "INSERT INTO database (name, origin, version) VALUES (?, ?, ?)",
            params![
                db_info.name.to_owned(),
                db_info.origin.ascii_serialization().into_owned(),
                i64::from_ne_bytes(0_u64.to_ne_bytes())
            ],
        )?;
        Ok(connection)
    }

    fn get(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
    ) -> Result<Option<object_data_model::Model>, Error> {
        let (condition, params) = range_to_condition(store.id, key_range);
        connection
            .prepare(&format!(
                "SELECT object_store_id, key, data FROM object_data \
                 WHERE {condition} ORDER BY key ASC LIMIT 1"
            ))?
            .query_one(params_from_iter(params), |row| {
                object_data_model::Model::try_from(row)
            })
            .optional()
    }

    fn get_key(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
    ) -> Result<Option<Vec<u8>>, Error> {
        Self::get(connection, store, key_range).map(|opt| opt.map(|model| model.key))
    }

    fn get_item(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
    ) -> Result<Option<Vec<u8>>, Error> {
        Self::get(connection, store, key_range).map(|opt| opt.map(|model| model.data))
    }

    fn get_all(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
        count: Option<u32>,
    ) -> Result<Vec<object_data_model::Model>, Error> {
        let (condition, mut params) = range_to_condition(store.id, key_range);
        // A negative limit means no limit.
        params.push(Value::from(count.map_or(-1, i64::from)));
        let mut stmt = connection.prepare(&format!(
            "SELECT object_store_id, key, data FROM object_data \
             WHERE {condition} ORDER BY key ASC LIMIT ?"
        ))?;
        let models = stmt
            .query_and_then(params_from_iter(params), |row| {
                object_data_model::Model::try_from(row)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(models)
    }

    fn get_all_keys(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
        count: Option<u32>,
    ) -> Result<Vec<Vec<u8>>, Error> {
        Self::get_all(connection, store, key_range, count)
            .map(|models| models.into_iter().map(|m| m.key).collect())
    }

    fn get_all_items(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
        count: Option<u32>,
    ) -> Result<Vec<Vec<u8>>, Error> {
        Self::get_all(connection, store, key_range, count)
            .map(|models| models.into_iter().map(|m| m.data).collect())
    }

    fn get_all_records(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
    ) -> Result<Vec<IndexedDBRecord>, Error> {
        Self::get_all(connection, store, key_range, None)?
            .into_iter()
            .map(|model| {
                let key = encoding::deserialize(&model.key).ok_or(Error::InvalidQuery)?;
                Ok(IndexedDBRecord {
                    primary_key: key.clone(),
                    key,
                    value: model.data,
                })
            })
            .collect()
    }

    fn read_index(
        connection: &Connection,
        store: object_store_model::Model,
        name: Vec<u16>,
        snapshot: Option<&mut ReadSnapshot>,
        range: IndexedDBKeyRange,
        limit: Option<u32>,
        kind: IndexReadKind,
    ) -> Result<IndexResult, Error> {
        let (id, unique, pending) = if let Some(index) = snapshot.as_deref()
            .and_then(|snapshot| snapshot.index.as_ref())
            .filter(|index| index.store_id == store.id && index.name == name)
        {
            (index.id, index.unique, index.pending)
        } else {
            let (id, unique, pending): (i64, bool, bool) = connection.prepare_cached(
                "SELECT id, unique_index, EXISTS(SELECT 1 FROM pending_index_keys WHERE index_id = i.id)
                 FROM object_store_index i WHERE object_store_id = ? AND name = ?"
            )?.query_row(params![store.id, object_store_index_model::sql_name(&name)],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            if let Some(snapshot) = snapshot {
                snapshot.index = Some(IndexMetadata { store_id: store.id, name, id, unique, pending });
            }
            (id, unique, pending)
        };
        if pending {
            return Self::get_all_records(connection, store, IndexedDBKeyRange::default())
                .map(IndexResult::Unindexed);
        }
        // Exact getKey requests need neither a dynamic range predicate nor
        // a copy of the primary key blob. Duplicate values sort by primary key.
        if matches!(kind, IndexReadKind::Key) && let Some(key) = range.as_singleton() {
            let sql = if unique {
                "SELECT object_data_key FROM unique_index_data WHERE index_id = ? AND value = ?"
            } else {
                "SELECT object_data_key FROM index_data WHERE index_id = ? AND value = ?
                 ORDER BY object_data_key LIMIT 1"
            };
            let result = connection
                .prepare_cached(sql)?
                .query_row(params![id, encoding::serialize(key)], |row| {
                    let bytes = row.get_ref(0)?.as_blob().map_err(|_| Error::InvalidQuery)?;
                    encoding::deserialize(bytes).ok_or(Error::InvalidQuery)
                })
                .optional()?;
            return Ok(IndexResult::Keys(result.into_iter().collect()));
        }
        let table = if unique {
            "unique_index_data"
        } else {
            "index_data"
        };
        let (condition, mut params) = key_condition("i.index_id", id, "i.value", range);
        if matches!(kind, IndexReadKind::Count) {
            return connection
                .prepare_cached(&format!("SELECT COUNT(*) FROM {table} i WHERE {condition}"))?
                .query_row(params_from_iter(params), |row| row.get(0))
                .map(IndexResult::Count);
        }
        let limit = match kind {
            IndexReadKind::Key | IndexReadKind::Value => 1,
            _ => limit.filter(|limit| *limit != 0).map_or(-1, i64::from),
        };
        params.push(Value::from(limit));
        let suffix = format!("WHERE {condition} ORDER BY i.value, i.object_data_key LIMIT ?");
        if matches!(kind, IndexReadKind::Keys | IndexReadKind::Key) {
            let mut query = connection
                .prepare_cached(&format!("SELECT i.object_data_key FROM {table} i {suffix}"))?;
            query
                .query_map(params_from_iter(params), |row| {
                    encoding::deserialize(&row.get::<_, Vec<u8>>(0)?).ok_or(Error::InvalidQuery)
                })?
                .collect::<Result<Vec<_>, _>>()
                .map(IndexResult::Keys)
        } else {
            let mut query = connection.prepare_cached(&format!(
                "SELECT d.data FROM {table} i JOIN object_data d
                 ON d.object_store_id = i.object_store_id AND d.key = i.object_data_key {suffix}"
            ))?;
            query
                .query_map(params_from_iter(params), |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()
                .map(IndexResult::Values)
        }
    }

    // One failed request may be canceled by script without aborting its
    // transaction. Keep the previous value, key generator and secondary
    // entries intact until every unique key has been accepted.
    fn put_with_indexes(
        connection: &mut Connection,
        store: object_store_model::Model,
        key: IndexedDBKeyType,
        value: Vec<u8>,
        should_overwrite: bool,
        next_number: Option<i64>,
        indexes: Vec<(Vec<u16>, Vec<IndexedDBKeyType>)>,
    ) -> Result<PutItemResult, Error> {
        if indexes.is_empty() && next_number.is_none() {
            return Self::put_item(connection, store, key, value, should_overwrite, next_number);
        }
        let transaction = connection.savepoint()?;
        let store_id = store.id;
        let result = Self::put_item(
            &transaction,
            store,
            key,
            value,
            should_overwrite,
            next_number,
        )?;
        let PutItemResult::Key(primary_key) = &result else {
            return Ok(result);
        };
        let primary_key = encoding::serialize(primary_key);
        for (name, keys) in indexes {
            let (index_id, unique): (i64, bool) = transaction.prepare_cached(
                "SELECT id, unique_index FROM object_store_index WHERE object_store_id = ? AND name = ?")?.query_row(
                params![store_id, object_store_index_model::sql_name(&name)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if !Self::insert_index_keys(
                &transaction,
                store_id,
                index_id,
                unique,
                &primary_key,
                keys,
            )? {
                return Ok(PutItemResult::CannotOverwrite);
            }
        }
        transaction.commit()?;
        Ok(result)
    }

    fn insert_index_keys(
        connection: &Connection,
        store_id: i32,
        index_id: i64,
        unique: bool,
        primary_key: &[u8],
        keys: Vec<IndexedDBKeyType>,
    ) -> Result<bool, Error> {
        let sql = if unique {
            "INSERT INTO unique_index_data (index_id, value, object_store_id, object_data_key)
                 VALUES (?, ?, ?, ?) ON CONFLICT(index_id, value) DO NOTHING"
            } else {
                "INSERT INTO index_data (index_id, value, object_store_id, object_data_key)
                 VALUES (?, ?, ?, ?)"
        };
        let mut insert = connection.prepare_cached(sql)?;
        for key in keys {
            if insert.execute(params![
                index_id,
                encoding::serialize(&key),
                store_id,
                primary_key
            ])? == 0
            {
                return Ok(false);
            }
        }
        connection
            .prepare_cached(
                "DELETE FROM pending_index_keys WHERE index_id = ? AND object_data_key = ?",
            )?
            .execute(params![index_id, primary_key])?;
        Ok(true)
    }

    fn populate_index(
        connection: &Connection,
        store: object_store_model::Model,
        name: Vec<u16>,
        key_path: KeyPath,
        unique: bool,
        multi_entry: bool,
        entries: Vec<(IndexedDBKeyType, Vec<IndexedDBKeyType>)>,
    ) -> Result<CreateObjectResult, Error> {
        let transaction = connection.unchecked_transaction()?;
        if Self::create_index(
            &transaction,
            &store.name,
            name,
            key_path,
            unique,
            multi_entry,
        )? == CreateObjectResult::AlreadyExists
        {
            return Ok(CreateObjectResult::AlreadyExists);
        }
        let index_id = transaction.last_insert_rowid();
        for (primary_key, keys) in entries {
            if !Self::insert_index_keys(
                &transaction,
                store.id,
                index_id,
                unique,
                &encoding::serialize(&primary_key),
                keys,
            )? {
                return Ok(CreateObjectResult::AlreadyExists);
            }
        }
        transaction.commit()?;
        Ok(CreateObjectResult::Created)
    }

    fn put_item(
        connection: &Connection,
        store: object_store_model::Model,
        key: IndexedDBKeyType,
        value: Vec<u8>,
        should_overwrite: bool,
        key_generator_current_number: Option<i64>,
    ) -> Result<PutItemResult, Error> {
        let key_bytes = encoding::serialize(&key);
        // Keep UPDATE separate so legacy rows with pending index keys retain
        // the conflict handling of the pending-key trigger.
        let exists = connection
            .prepare_cached("SELECT 1 FROM object_data WHERE object_store_id = ? AND key = ?")?
            .exists(params![store.id, key_bytes])?;
        let sql = if exists {
            if !should_overwrite {
                return Ok(PutItemResult::CannotOverwrite);
            }
            "UPDATE object_data SET data = ?3 WHERE object_store_id = ?1 AND key = ?2"
        } else {
            "INSERT INTO object_data (object_store_id, key, data) VALUES (?, ?, ?)"
        };
        connection.prepare_cached(sql)?.execute(params![store.id, key_bytes, value])?;
        if let Some(next_key_generator_current_number) = key_generator_current_number {
            connection
                .prepare_cached("UPDATE object_store SET auto_increment = ? WHERE id = ?")?
                .execute(params![next_key_generator_current_number, store.id])?;
        }
        Ok(PutItemResult::Key(key))
    }

    fn delete_item(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
    ) -> Result<(), Error> {
        let (condition, params) = range_to_condition(store.id, key_range);
        connection.execute(
            &format!("DELETE FROM object_data WHERE {condition}"),
            params_from_iter(params),
        )?;
        Ok(())
    }

    fn clear(connection: &Connection, store: object_store_model::Model) -> Result<(), Error> {
        connection.execute(
            "DELETE FROM object_data WHERE object_store_id = ?",
            params![store.id],
        )?;
        Ok(())
    }

    fn count(
        connection: &Connection,
        store: object_store_model::Model,
        key_range: IndexedDBKeyRange,
    ) -> Result<usize, Error> {
        let (condition, params) = range_to_condition(store.id, key_range);
        connection
            .query_row(
                &format!("SELECT COUNT(key) FROM object_data WHERE {condition}"),
                params_from_iter(params),
                |row| row.get(0),
            )
            .map(|count: i64| count as usize)
    }

    fn create_store(
        connection: &Connection,
        store_name: &str,
        key_path: Option<KeyPath>,
        auto_increment: bool,
    ) -> Result<CreateObjectResult, Error> {
        let mut stmt = connection.prepare_cached("SELECT * FROM object_store WHERE name = ?")?;
        if stmt.exists(params![store_name.to_string()])? {
            // Store already exists
            return Ok(CreateObjectResult::AlreadyExists);
        }
        connection.execute(
            "INSERT INTO object_store (name, key_path, auto_increment) VALUES (?, ?, ?)",
            params![
                store_name.to_string(),
                key_path.map(|v| postcard::to_stdvec(&v).unwrap()),
                auto_increment as i32
            ],
        )?;
        Ok(CreateObjectResult::Created)
    }

    fn delete_store(connection: &Connection, store_name: &str) -> Result<(), Error> {
        // https://www.w3.org/TR/IndexedDB-3/#dom-idbdatabase-deleteobjectstore
        // Step 7. Destroy store.
        let object_store = Self::object_store_by_name(connection, store_name)?;

        connection.execute(
            "DELETE FROM index_data WHERE object_store_id = ?",
            params![object_store.id],
        )?;
        connection.execute(
            "DELETE FROM unique_index_data WHERE object_store_id = ?",
            params![object_store.id],
        )?;
        connection.execute(
            "DELETE FROM object_store_index WHERE object_store_id = ?",
            params![object_store.id],
        )?;
        connection.execute(
            "DELETE FROM object_data WHERE object_store_id = ?",
            params![object_store.id],
        )?;
        let result = connection.execute(
            "DELETE FROM object_store WHERE id = ?",
            params![object_store.id],
        )?;
        if result == 0 {
            Err(Error::QueryReturnedNoRows)
        } else if result > 1 {
            Err(Error::QueryReturnedMoreThanOneRow)
        } else {
            Ok(())
        }
    }

    fn rename_store(
        connection: &Connection,
        store_name: &str,
        new_name: &str,
    ) -> Result<(), Error> {
        let result = connection.execute(
            "UPDATE object_store SET name = ? WHERE name = ?",
            params![new_name, store_name],
        )?;
        if result == 0 {
            Err(Error::QueryReturnedNoRows)
        } else {
            Ok(())
        }
    }

    fn create_index(
        connection: &Connection,
        store_name: &str,
        index_name: Vec<u16>,
        key_path: KeyPath,
        unique: bool,
        multi_entry: bool,
    ) -> Result<CreateObjectResult, Error> {
        let object_store = connection.query_row(
            "SELECT * FROM object_store WHERE name = ?",
            params![store_name.to_string()],
            |row| object_store_model::Model::try_from(row),
        )?;

        let index_exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT * FROM object_store_index WHERE name = ? AND object_store_id = ?)",
            params![object_store_index_model::sql_name(&index_name), object_store.id],
            |row| row.get(0),
        )?;
        if index_exists {
            return Ok(CreateObjectResult::AlreadyExists);
        }

        connection.execute(
            "INSERT INTO object_store_index (object_store_id, name, key_path, unique_index, multi_entry_index)\
            VALUES (?, ?, ?, ?, ?)",
            params![
                object_store.id,
                object_store_index_model::sql_name(&index_name),
                postcard::to_stdvec(&key_path).unwrap(),
                unique,
                multi_entry,
            ],
        )?;
        Ok(CreateObjectResult::Created)
    }

    fn rename_index(
        connection: &Connection,
        store_name: &str,
        index_name: &[u16],
        new_name: &[u16],
    ) -> Result<(), Error> {
        let object_store = connection.query_row(
            "SELECT * FROM object_store WHERE name = ?",
            params![store_name],
            |row| object_store_model::Model::try_from(row),
        )?;

        // Rename the index if it exists
        let _ = connection.execute(
            "UPDATE object_store_index SET name = ? WHERE name = ? AND object_store_id = ?",
            params![
                object_store_index_model::sql_name(new_name),
                object_store_index_model::sql_name(index_name),
                object_store.id
            ],
        )?;
        Ok(())
    }

    fn delete_index(
        connection: &Connection,
        store_name: &str,
        index_name: Vec<u16>,
    ) -> Result<(), Error> {
        let object_store = connection.query_row(
            "SELECT * FROM object_store WHERE name = ?",
            params![store_name.to_string()],
            |row| Ok(object_store_model::Model::try_from(row).unwrap()),
        )?;

        // Delete the index if it exists
        let _ = connection.execute(
            "DELETE FROM object_store_index WHERE name = ? AND object_store_id = ?",
            params![
                object_store_index_model::sql_name(&index_name),
                object_store.id
            ],
        )?;
        Ok(())
    }
}

impl KvsEngine for SqliteEngine {
    type Error = Error;

    fn create_store(
        &self,
        store_name: &str,
        key_path: Option<KeyPath>,
        auto_increment: bool,
    ) -> Result<CreateObjectResult, Self::Error> {
        Self::create_store(&self.connection, store_name, key_path, auto_increment)
    }
    fn create_index(
        &self,
        store_name: &str,
        index_name: Vec<u16>,
        key_path: KeyPath,
        unique: bool,
        multi_entry: bool,
    ) -> Result<CreateObjectResult, Self::Error> {
        Self::create_index(
            &self.connection,
            store_name,
            index_name,
            key_path,
            unique,
            multi_entry,
        )
    }

    fn delete_store(&self, store_name: &str) -> Result<(), Self::Error> {
        Self::delete_store(&self.connection, store_name)
    }

    fn rename_store(&self, store_name: &str, new_name: &str) -> Result<(), Self::Error> {
        Self::rename_store(&self.connection, store_name, new_name)
    }

    fn close_store(&self, _store_name: &str) -> Result<(), Self::Error> {
        // TODO: do something
        Ok(())
    }

    fn begin_write(&mut self) -> Result<(), Error> {
        if self.writer.is_some() {
            return Err(Error::InvalidQuery);
        }
        let cached = self
            .idle_worker
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        let connection = cached.map_or_else(|| Connection::open(&self.db_path), Ok)?;
        connection.execute_batch("BEGIN DEFERRED")?;
        self.writer = Some(Arc::new(Mutex::new(Some(connection))));
        Ok(())
    }

    fn end_write(&mut self, commit: bool) -> Result<(), Error> {
        let slot = self.writer.take().ok_or(Error::InvalidQuery)?;
        let connection = slot
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .ok_or(Error::InvalidQuery)?;
        // An I/O error may already have rolled back the SQLite transaction.
        // Only return a clean handle to the pool after successful completion.
        connection.execute_batch(if commit { "COMMIT" } else { "ROLLBACK" })?;
        if let Ok(mut idle) = self.idle_worker.lock() {
            *idle = Some(connection);
        }
        Ok(())
    }

    fn process_transaction(
        &self,
        transaction: KvsTransaction,
        on_complete: Box<dyn FnOnce() + Send + 'static>,
    ) {
        let spawning_pool = if transaction.mode == IndexedDBTxnMode::Readonly {
            self.read_pool.clone()
        } else {
            self.write_pool.clone()
        };
        let path = self.db_path.clone();
        let writer = transaction.mode == IndexedDBTxnMode::Readwrite;
        let batch_reads = transaction.mode == IndexedDBTxnMode::Readonly &&
            transaction.requests.len() > 1;
        let worker_slot = if writer {
            let Some(slot) = self.writer.clone() else {
                for request in transaction.requests {
                    request.operation.notify_error(BackendError::Abort);
                }
                on_complete();
                return;
            };
            slot
        } else {
            self.idle_worker.clone()
        };
        spawning_pool.spawn(move || {
            // Reuse one connection per database, never holding the lock during
            // a query. Concurrent transactions can still open separate handles.
            let cached = worker_slot.lock().ok().and_then(|mut slot| slot.take());
            let opened = if writer {
                cached.filter(|db| !db.is_autocommit()).ok_or(Error::InvalidQuery)
            } else {
                cached.map_or_else(|| Connection::open(path), Ok)
            };
            let mut connection = match opened {
                Ok(connection) => connection,
                Err(error) => {
                    for request in transaction.requests {
                        request
                            .operation
                            .notify_error(BackendError::DbErr(format!("{error:?}")));
                    }
                    on_complete();
                    return;
                },
            };
            // Share the read lock across requests already queued together. Never
            // keep it across a callback round trip or return it to the pool.
            let mut snapshot = (batch_reads && connection.execute_batch("BEGIN DEFERRED").is_ok())
                .then(ReadSnapshot::default);
            for request in transaction.requests {
                if (writer || snapshot.is_some()) && connection.is_autocommit() {
                    request.operation.notify_error(BackendError::Abort);
                    continue;
                }
                if let AsyncOperation::Schema(AsyncSchemaOperation::CreateObjectStore {
                    callback,
                    key_path,
                    auto_increment
                }) = &request.operation {
                    if let Err(error) =
                        Self::create_store(&connection, &request.store_name, key_path.clone(), *auto_increment)
                    {
                        let _ = callback.send(BackendError::DbErr(format!("{error:?}")));
                    }
                    continue;
                }

                let object_store = if let Some(store) = snapshot.as_ref()
                    .and_then(|snapshot| snapshot.store.as_ref())
                    .filter(|store| store.name == request.store_name)
                {
                    store.clone()
                } else {
                    match Self::object_store_by_name(&connection, &request.store_name) {
                        Ok(store) => {
                            if let Some(snapshot) = &mut snapshot {
                                snapshot.store = Some(store.clone());
                            }
                            store
                        },
                        Err(Error::QueryReturnedNoRows) => {
                            request.operation.notify_error(BackendError::StoreNotFound);
                            continue;
                        },
                        Err(error) => {
                            request.operation.notify_error(BackendError::DbErr(format!("{error:?}")));
                            continue;
                        },
                    }
                };

                match request.operation {
                    AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                        callback,
                        key,
                        value,
                        index_keys,
                        should_overwrite,
                        key_generator_current_number,
                    }) => {
                        let (key, key_generator_current_number) = match key {
                            Some(key) => (key, key_generator_current_number),
                            None => {
                                if object_store.auto_increment == 0 {
                                    if let Err(error) = callback.send(Err(BackendError::DbErr(
                                        "Missing key for PutItem request".to_string(),
                                    ))) {
                                        warn!("Failed to send PutItem missing key error: {error:?}");
                                    }
                                    continue;
                                }
                                let Some(next_key_generator_current_number) =
                                    object_store.auto_increment.checked_add(1)
                                else {
                                    if let Err(error) = callback.send(Err(BackendError::DbErr(
                                        "Key generator overflow".to_string(),
                                    ))) {
                                        warn!(
                                            "Failed to send PutItem key generator overflow error: {error:?}"
                                        );
                                    }
                                    continue;
                                };
                                (
                                    IndexedDBKeyType::Number(object_store.auto_increment as f64),
                                    Some(next_key_generator_current_number),
                                )
                            },
                        };
                        let _ = callback.send(
                            Self::put_with_indexes(
                                &mut connection,
                                object_store,
                                key,
                                value,
                                should_overwrite,
                                key_generator_current_number,
                                index_keys,
                            )
                            .map_err(|e| BackendError::DbErr(format!("{:?}", e))),
                        );
                    },
                    AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetItem {
                        callback,
                        key_range,
                    }) => {
                        let _ = callback.send(
                            Self::get_item(&connection, object_store, key_range)
                                .map_err(|e| BackendError::DbErr(format!("{:?}", e))),
                        );
                    },
                    AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetAllKeys {
                        callback,
                        key_range,
                        count,
                    }) => {
                        let _ = callback.send(
                            Self::get_all_keys(&connection, object_store, key_range, count)
                                .map(|keys| {
                                    keys.into_iter()
                                        .map(|k| encoding::deserialize(&k).unwrap())
                                        .collect()
                                })
                                .map_err(|e| BackendError::DbErr(format!("{:?}", e))),
                        );
                    },
                    AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetAllItems {
                        callback,
                        key_range,
                        count,
                    }) => {
                        let _ = callback.send(
                            Self::get_all_items(&connection, object_store, key_range, count)
                                .map_err(|e| BackendError::DbErr(format!("{:?}", e))),
                        );
                    },
                    AsyncOperation::ReadWrite(AsyncReadWriteOperation::RemoveItem {
                        callback,
                        key_range,
                    }) => {
                        let _ = callback.send(
                            Self::delete_item(&connection, object_store, key_range)
                                .map_err(|e| BackendError::DbErr(format!("{:?}", e))),
                        );
                    },
                    AsyncOperation::ReadOnly(AsyncReadOnlyOperation::Count {
                        callback,
                        key_range,
                    }) => {
                        let _ = callback.send(
                            Self::count(&connection, object_store, key_range)
                                .map(|r| r as u64)
                                .map_err(|e| BackendError::DbErr(format!("{:?}", e))),
                        );
                    },
                    AsyncOperation::ReadOnly(AsyncReadOnlyOperation::ReadIndex {
                        callback, name, kind, range, limit,
                    }) => {
                        let _ = callback.send(Self::read_index(&connection, object_store, name, snapshot.as_mut(), range, limit, kind)
                            .map_err(|error| BackendError::DbErr(error.to_string())));
                    },
                    AsyncOperation::ReadOnly(AsyncReadOnlyOperation::Iterate { callback, key_range }) => {
                        let _ = callback.send(Self::get_all_records(&connection, object_store, key_range)
                            .map_err(|error| BackendError::DbErr(error.to_string())));
                    },
                    AsyncOperation::ReadWrite(AsyncReadWriteOperation::Clear(sender)) => {
                        let _ = sender.send(
                            Self::clear(&connection, object_store)
                                .map_err(|e| BackendError::DbErr(format!("{:?}", e))),
                        );
                    },
                    AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetKey {
                        callback,
                        key_range,
                    }) => {
                        let _ = callback.send(
                            Self::get_key(&connection, object_store, key_range)
                                .map(|key| key.map(|k| encoding::deserialize(&k).unwrap()))
                                .map_err(|e| BackendError::DbErr(format!("{:?}", e))),
                        );
                    },
                    AsyncOperation::Schema(AsyncSchemaOperation::ReadIndexRecords { callback }) => {
                        let result = Self::get_all_records(&connection, object_store, IndexedDBKeyRange::default())
                            .map_err(|error| BackendError::DbErr(error.to_string()));
                        let _ = callback.send(result);
                    },
                    AsyncOperation::Schema(AsyncSchemaOperation::CreateIndex {
                        callback, index_name, key_path, unique, multi_entry, entries,
                    }) => {
                        let result = Self::populate_index(&connection, object_store, index_name, key_path,
                            unique, multi_entry, entries).map_err(|error| BackendError::DbErr(error.to_string()));
                        let _ = callback.send(result);
                    },
                    AsyncOperation::Schema(AsyncSchemaOperation::CreateObjectStore { .. }) => {
                        unreachable!("Should be handled above");
                    },
                    AsyncOperation::Schema(AsyncSchemaOperation::DeleteIndex { index_name, callback }) => {
                        if let Err(error) = Self::delete_index(&connection, &request.store_name, index_name) {
                            let _ = callback.send(BackendError::DbErr(format!("{error:?}")));
                        }
                    },
                    AsyncOperation::Schema(AsyncSchemaOperation::RenameObjectStore { callback, new_name }) => {
                        if let Err(error) = Self::rename_store(&connection, &request.store_name, &new_name) {
                            let _ = callback.send(BackendError::DbErr(format!("{error:?}")));
                        }
                    },
                    AsyncOperation::Schema(AsyncSchemaOperation::DeleteObjectStore { callback }) => {
                        if let Err(error) = Self::delete_store(&connection, &request.store_name) {
                            let _ = callback.send(BackendError::DbErr(format!("{error:?}")));
                        }
                    },
                    AsyncOperation::Schema(AsyncSchemaOperation::RenameIndex { index_name, new_name, callback }) =>  {
                        if let Err(error) = Self::rename_index(
                            &connection,
                            &request.store_name,
                            &index_name,
                            &new_name
                        ) {
                            let _ = callback.send(BackendError::DbErr(format!("{error:?}")));
                        }
                    },
                }
            }
            if snapshot.is_some() && !connection.is_autocommit() {
                // Read-only snapshots have nothing to commit. A failed rollback
                // leaves the connection ineligible for reuse below.
                let _ = connection.execute_batch("ROLLBACK");
            }
            if connection.is_autocommit() != writer && let Ok(mut slot) = worker_slot.lock() {
                *slot = Some(connection);
            }
            on_complete();
        });
    }

    fn key_generator_current_number(&self, store_name: &str) -> Option<i64> {
        self.connection
            .prepare_cached("SELECT * FROM object_store WHERE name = ?")
            .and_then(|mut stmt| {
                stmt.query_row(params![store_name.to_string()], |r| {
                    let object_store = object_store_model::Model::try_from(r).unwrap();
                    Ok(object_store.auto_increment)
                })
            })
            .optional()
            .unwrap()
            .and_then(|current_number| (current_number != 0).then_some(current_number))
    }

    fn set_key_generator_current_number(
        &self,
        store_name: &str,
        current_number: i64,
    ) -> Result<(), Self::Error> {
        // Ensure missing store is reported as QueryReturnedNoRows even when an
        // UPDATE might affect zero rows due to no-op assignment.
        let store_exists: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM object_store WHERE name = ?)",
            params![store_name],
            |row| row.get(0),
        )?;
        if !store_exists {
            return Err(Error::QueryReturnedNoRows);
        }

        let rows_affected = self.connection.execute(
            "UPDATE object_store SET auto_increment = ? WHERE name = ?",
            params![current_number, store_name],
        )?;
        if rows_affected > 1 {
            return Err(Error::QueryReturnedMoreThanOneRow);
        }
        Ok(())
    }

    fn key_path(&self, store_name: &str) -> Option<KeyPath> {
        self.connection
            .prepare_cached("SELECT * FROM object_store WHERE name = ?")
            .and_then(|mut stmt| {
                stmt.query_row(params![store_name.to_string()], |r| {
                    let object_store = object_store_model::Model::try_from(r).unwrap();
                    Ok(object_store
                        .key_path
                        .map(|key_path| postcard::from_bytes(&key_path).unwrap()))
                })
            })
            .optional()
            .unwrap()
            // TODO: Wrong, same issues as has_key_generator
            .unwrap_or_default()
    }

    fn object_store_names(&self) -> Result<Vec<String>, Self::Error> {
        let mut stmt = self.connection.prepare("SELECT name FROM object_store")?;
        stmt.query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()
    }

    fn object_store_ids(&self) -> Result<Vec<(i64, String)>, Self::Error> {
        let mut stmt = self
            .connection
            .prepare("SELECT id, name FROM object_store")?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()
    }

    fn indexes(&self, store_name: &str) -> Result<Vec<IndexedDBIndex>, Self::Error> {
        let object_store = self.connection.query_row(
            "SELECT * FROM object_store WHERE name = ?",
            params![store_name.to_string()],
            |row| object_store_model::Model::try_from(row),
        )?;

        let mut stmt = self
            .connection
            .prepare("SELECT * FROM object_store_index WHERE object_store_id = ?")?;
        let indexes = stmt
            .query_map(params![object_store.id], |row| {
                let model = object_store_index_model::Model::try_from(row)?;
                Ok(IndexedDBIndex {
                    name: model.name,
                    key_path: postcard::from_bytes(&model.key_path).unwrap(),
                    unique: model.unique_index,
                    multi_entry: model.multi_entry_index,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(indexes)
    }

    fn delete_index(&self, store_name: &str, index_name: Vec<u16>) -> Result<(), Self::Error> {
        Self::delete_index(&self.connection, store_name, index_name)
    }

    fn version(&self) -> Result<u64, Self::Error> {
        let version: i64 =
            self.connection
                .query_row("SELECT version FROM database LIMIT 1", [], |row| row.get(0))?;
        Ok(u64::from_ne_bytes(version.to_ne_bytes()))
    }

    fn set_version(&self, version: u64) -> Result<(), Self::Error> {
        let rows_affected = self.connection.execute(
            "UPDATE database SET version = ?",
            params![i64::from_ne_bytes(version.to_ne_bytes())],
        )?;
        if rows_affected == 0 {
            return Err(Error::QueryReturnedNoRows);
        }
        Ok(())
    }
}

fn get_db_status(connection: &Connection, op: i32) -> Result<i32, i32> {
    let mut p_curr = 0;
    let mut p_hiwater = 0;
    let res = unsafe {
        rusqlite::ffi::sqlite3_db_status(connection.handle(), op, &mut p_curr, &mut p_hiwater, 0)
    };
    if res != 0 { Err(res) } else { Ok(p_curr) }
}

impl MallocSizeOf for SqliteEngine {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        fn connection_size(connection: &Connection) -> usize {
            // 48 KB (3.3.1 at https://sqlite.org/malloc.html)
            const DEFAULT_LOOKASIDE_SIZE: usize = 48 * 1024;

            DEFAULT_LOOKASIDE_SIZE
                + get_db_status(connection, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_USED_SHARED)
                    .unwrap_or_default() as usize
                + get_db_status(connection, rusqlite::ffi::SQLITE_DBSTATUS_SCHEMA_USED)
                    .unwrap_or_default() as usize
                + get_db_status(connection, rusqlite::ffi::SQLITE_DBSTATUS_STMT_USED)
                    .unwrap_or_default() as usize
        }
        let idle_size = self
            .idle_worker
            .try_lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(connection_size))
            .unwrap_or(0);
        let writer_size = self
            .writer
            .as_ref()
            .and_then(|writer| writer.try_lock().ok())
            .and_then(|slot| slot.as_ref().map(connection_size))
            .unwrap_or(0);
        self.created_db_path.size_of(ops)
            + connection_size(&self.connection)
            + idle_size
            + writer_size
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::Arc;

    use profile_traits::generic_callback::GenericCallback;
    use serde::{Deserialize, Serialize};
    use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
    use servo_base::id::{PIPELINE_NAMESPACE, PipelineNamespace, PipelineNamespaceId, WebViewId};
    use servo_base::threadpool::ThreadPool;
    use servo_url::ImmutableOrigin;
    use servo_url::origin::Scheme;
    use storage_traits::client_storage::{
        ClientStorageThreadHandle, StorageIdentifier, StorageProxyMap, StorageType,
    };
    use storage_traits::indexeddb::{
        AsyncOperation, AsyncReadOnlyOperation, AsyncReadWriteOperation, CreateObjectResult,
        IndexedDBKeyRange, IndexedDBKeyType, IndexedDBTxnMode, KeyPath, PutItemResult,
    };
    use url::Host;

    use crate::indexeddb::IndexedDBDescription;
    use crate::indexeddb::engines::sqlite::encoding;
    use crate::indexeddb::engines::{KvsEngine, KvsOperation, KvsTransaction, SqliteEngine};
    use crate::{ClientStorageThreadFactory, DataDirectory};

    fn install_test_namespace() {
        PipelineNamespace::install(PipelineNamespaceId(1));
    }

    fn test_origin() -> ImmutableOrigin {
        ImmutableOrigin::Tuple(
            Scheme::Other("test_origin".to_string()),
            Host::Domain("localhost".to_string()),
            80,
        )
    }

    fn get_pool() -> Arc<ThreadPool> {
        ThreadPool::global()
    }

    fn create_db(
        db_name: String,
    ) -> (
        DataDirectory,
        PathBuf,
        bool,
        StorageProxyMap,
        ClientStorageThreadHandle,
    ) {
        if PIPELINE_NAMESPACE.get().is_none() {
            install_test_namespace();
        }
        let storage_directory = DataDirectory::temporary_with_fallback(None);
        let handle: ClientStorageThreadHandle = ClientStorageThreadFactory::new(&storage_directory);

        let storage_proxy_map = handle
            .obtain_a_storage_bottle_map(
                StorageType::Local,
                Some(WebViewId::new(servo_base::id::TEST_PAINTER_ID)),
                StorageIdentifier::IndexedDB,
                test_origin(),
            )
            .recv()
            .unwrap()
            .unwrap();
        let (path, created) = handle
            .create_database(storage_proxy_map.bottle_id, db_name)
            .recv()
            .unwrap()
            .unwrap();
        (storage_directory, path, created, storage_proxy_map, handle)
    }

    #[test]
    fn test_cycle() {
        let (_data_directory, path, created, proxy_map, handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        // Test create
        let db = SqliteEngine::new(
            path.clone(),
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool.clone(),
        )
        .unwrap();
        drop(db);

        // Test open
        let db = SqliteEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool.clone(),
        )
        .unwrap();
        let version = db.version().expect("Failed to get version");
        assert_eq!(version, 0);
        db.set_version(5).unwrap();
        let new_version = db.version().expect("Failed to get new version");
        assert_eq!(new_version, 5);
        drop(db);
        handle
            .delete_database(proxy_map.bottle_id, "test_db".to_string())
            .recv()
            .unwrap()
            .expect("Failed to delete database");
    }

    #[test]
    fn test_create_store() {
        let (_data_directory, path, created, _proxy_map, _handle) =
            create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = SqliteEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        let store_name = "test_store";
        let result = db.create_store(store_name, None, true);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::Created);
        // Try to create the same store again
        let result = db.create_store(store_name, None, false);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::AlreadyExists);
        // Ensure store was not overwritten
        assert!(db.key_generator_current_number(store_name).is_some());
    }

    #[test]
    fn test_create_store_empty_name() {
        let (_data_directory, path, created, _proxy_map, _handle) =
            create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = SqliteEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        let store_name = "";
        let result = db.create_store(store_name, None, true);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::Created);
    }

    #[test]
    fn test_injection() {
        let (_data_directory, path, created, _proxy_map, _handle) =
            create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = SqliteEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        // Create a normal store
        let store_name1 = "test_store";
        let result = db.create_store(store_name1, None, true);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::Created);
        // Injection
        let store_name2 = "' OR 1=1 -- -";
        let result = db.create_store(store_name2, None, false);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::Created);
    }

    #[test]
    fn test_key_path() {
        let (_data_directory, path, created, _proxy_map, _handle) =
            create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = SqliteEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        let store_name = "test_store";
        let result = db.create_store(store_name, Some(KeyPath::String("test".to_string())), true);
        assert!(result.is_ok());
        assert_eq!(
            db.key_path(store_name),
            Some(KeyPath::String("test".to_string()))
        );
    }

    #[test]
    fn test_delete_store() {
        let (_data_directory, path, created, _proxy_map, _handle) =
            create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = SqliteEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        db.create_store("test_store", None, false)
            .expect("Failed to create store");
        // Delete the store
        db.delete_store("test_store")
            .expect("Failed to delete store");
        // Try to delete the same store again
        let result = db.delete_store("test_store");
        assert!(result.is_err());
        // Try to delete a non-existing store
        let result = db.delete_store("test_store");
        // Should work as per spec
        assert!(result.is_err());
    }

    #[test]
    fn test_delete_store_removes_store_records() {
        let (_data_directory, path, created, _proxy_map, _handle) =
            create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = SqliteEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();

        db.create_store("test_store", None, false)
            .expect("Failed to create store");
        let object_store = SqliteEngine::object_store_by_name(&db.connection, "test_store")
            .expect("Failed to fetch store metadata");
        SqliteEngine::put_item(
            &db.connection,
            object_store.clone(),
            IndexedDBKeyType::Number(1.0),
            vec![1, 2, 3],
            true,
            None,
        )
        .expect("Failed to insert item");

        let row_count_before: i64 = db
            .connection
            .query_row(
                "SELECT COUNT(*) FROM object_data WHERE object_store_id = ?",
                rusqlite::params![object_store.id],
                |row| row.get(0),
            )
            .expect("Failed to count rows before delete");
        assert_eq!(row_count_before, 1);

        db.delete_store("test_store")
            .expect("Failed to delete store");

        let row_count_after: i64 = db
            .connection
            .query_row(
                "SELECT COUNT(*) FROM object_data WHERE object_store_id = ?",
                rusqlite::params![object_store.id],
                |row| row.get(0),
            )
            .expect("Failed to count rows after delete");
        assert_eq!(row_count_after, 0);
    }

    #[test]
    fn test_async_operations() {
        fn get_channel<T>() -> (GenericSender<T>, GenericReceiver<T>)
        where
            T: for<'de> Deserialize<'de> + Serialize,
        {
            generic_channel::channel().unwrap()
        }

        fn get_callback<T>(chan: GenericSender<T>) -> GenericCallback<T>
        where
            T: for<'de> Deserialize<'de> + Serialize + Send + Sync,
        {
            GenericCallback::new(move |r| {
                assert!(chan.send(r.unwrap()).is_ok());
            })
            .expect("Could not construct callback")
        }

        let (_data_directory, path, created, _proxy_map, _handle) =
            create_db("test_db".to_string());
        let thread_pool = get_pool();
        let mut db = SqliteEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        let store_name = "test_store";
        db.create_store(store_name, None, false)
            .expect("Failed to create store");
        let put = get_channel();
        let put2 = get_channel();
        let put3 = get_channel();
        let put_dup = get_channel();
        let put_overwrite = get_channel();
        let get_item_some = get_channel();
        let get_item_none = get_channel();
        let get_all_items = get_channel();
        let count = get_channel();
        let remove = get_channel();
        let clear = get_channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        db.begin_write().unwrap();
        db.process_transaction(
            KvsTransaction {
                mode: IndexedDBTxnMode::Readwrite,
                requests: VecDeque::from(vec![
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put.0),
                            key: Some(IndexedDBKeyType::Number(1.0)),
                            value: vec![1, 2, 3],
                            index_keys: vec![],
                            should_overwrite: false,
                            key_generator_current_number: None,
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put2.0),
                            key: Some(IndexedDBKeyType::String("2.0".to_string())),
                            value: vec![4, 5, 6],
                            index_keys: vec![],
                            should_overwrite: false,
                            key_generator_current_number: None,
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put3.0),
                            key: Some(IndexedDBKeyType::Array(vec![
                                IndexedDBKeyType::String("3".to_string()),
                                IndexedDBKeyType::Number(0.0),
                            ])),
                            value: vec![7, 8, 9],
                            index_keys: vec![],
                            should_overwrite: false,
                            key_generator_current_number: None,
                        }),
                    },
                    // Try to put a duplicate key without overwrite
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put_dup.0),
                            key: Some(IndexedDBKeyType::Number(1.0)),
                            value: vec![10, 11, 12],
                            index_keys: vec![],
                            should_overwrite: false,
                            key_generator_current_number: None,
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put_overwrite.0),
                            key: Some(IndexedDBKeyType::Number(1.0)),
                            value: vec![13, 14, 15],
                            index_keys: vec![],
                            should_overwrite: true,
                            key_generator_current_number: None,
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetItem {
                            callback: get_callback(get_item_some.0),
                            key_range: IndexedDBKeyRange::only(IndexedDBKeyType::Number(1.0)),
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetItem {
                            callback: get_callback(get_item_none.0),
                            key_range: IndexedDBKeyRange::only(IndexedDBKeyType::Number(5.0)),
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetAllItems {
                            callback: get_callback(get_all_items.0),
                            key_range: IndexedDBKeyRange::lower_bound(
                                IndexedDBKeyType::Number(0.0),
                                false,
                            ),
                            count: None,
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadOnly(AsyncReadOnlyOperation::Count {
                            callback: get_callback(count.0),
                            key_range: IndexedDBKeyRange::only(IndexedDBKeyType::Number(1.0)),
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::RemoveItem {
                            callback: get_callback(remove.0),
                            key_range: IndexedDBKeyRange::only(IndexedDBKeyType::Number(1.0)),
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::Clear(
                            get_callback(clear.0),
                        )),
                    },
                ]),
            },
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        );
        done_rx.recv().unwrap();
        db.end_write(true).unwrap();
        put.1.recv().unwrap().unwrap();
        put2.1.recv().unwrap().unwrap();
        put3.1.recv().unwrap().unwrap();
        let err = put_dup.1.recv().unwrap().unwrap();
        assert_eq!(err, PutItemResult::CannotOverwrite);
        let overwritten = put_overwrite.1.recv().unwrap().unwrap();
        assert_eq!(
            overwritten,
            PutItemResult::Key(IndexedDBKeyType::Number(1.0))
        );
        let get_result = get_item_some.1.recv().unwrap();
        let value = get_result.unwrap();
        assert_eq!(value, Some(vec![13, 14, 15]));
        let get_result = get_item_none.1.recv().unwrap();
        let value = get_result.unwrap();
        assert_eq!(value, None);
        let all_items = get_all_items.1.recv().unwrap().unwrap();
        assert_eq!(all_items.len(), 3);
        // Check that all three items are present
        assert!(all_items.contains(&vec![13, 14, 15]));
        assert!(all_items.contains(&vec![4, 5, 6]));
        assert!(all_items.contains(&vec![7, 8, 9]));
        let amount = count.1.recv().unwrap().unwrap();
        assert_eq!(amount, 1);
        remove.1.recv().unwrap().unwrap();
        clear.1.recv().unwrap().unwrap();
    }

    #[test]
    fn test_key_range_reads() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        super::create::create_tables(&connection).unwrap();
        SqliteEngine::create_store(&connection, "store", None, false).unwrap();
        let store = SqliteEngine::object_store_by_name(&connection, "store").unwrap();
        for key in [3_u8, 1, 4, 2] {
            SqliteEngine::put_item(
                &connection,
                store.clone(),
                IndexedDBKeyType::Number(f64::from(key)),
                vec![key],
                false,
                None,
            )
            .unwrap();
        }

        // Make sure the queries don't rely on SQLite's default scan order.
        connection
            .pragma_update(None, "reverse_unordered_selects", true)
            .unwrap();
        let range = IndexedDBKeyRange::lower_bound(IndexedDBKeyType::Number(1.0), true);
        assert_eq!(
            SqliteEngine::get_item(&connection, store.clone(), range.clone()).unwrap(),
            Some(vec![2])
        );
        assert_eq!(
            SqliteEngine::get_all_items(&connection, store, range, Some(2)).unwrap(),
            vec![vec![2], vec![3]]
        );
    }

    #[test]
    fn test_delete_item_range_respects_open_bounds() {
        fn remaining_keys_after_delete(
            lower: i32,
            upper: i32,
            lower_open: bool,
            upper_open: bool,
        ) -> Vec<i32> {
            let (_data_directory, path, created, _proxy_map, _handle) =
                create_db("test_db".to_string());
            let thread_pool = get_pool();
            let db = SqliteEngine::new(
                path,
                created,
                &IndexedDBDescription {
                    name: "test_db".to_string(),
                    origin: test_origin(),
                },
                thread_pool,
            )
            .unwrap();
            let store_name = "test_store";
            db.create_store(store_name, None, false)
                .expect("Failed to create store");
            let store = SqliteEngine::object_store_by_name(&db.connection, store_name)
                .expect("Failed to get object store");

            for key in 1..=10 {
                SqliteEngine::put_item(
                    &db.connection,
                    store.clone(),
                    IndexedDBKeyType::Number(key as f64),
                    vec![key as u8],
                    false,
                    None,
                )
                .expect("Failed to seed object store");
            }

            SqliteEngine::delete_item(
                &db.connection,
                store.clone(),
                IndexedDBKeyRange::new(
                    Some(IndexedDBKeyType::Number(lower as f64)),
                    Some(IndexedDBKeyType::Number(upper as f64)),
                    lower_open,
                    upper_open,
                ),
            )
            .expect("Failed to delete key range");

            SqliteEngine::get_all_keys(&db.connection, store, IndexedDBKeyRange::default(), None)
                .expect("Failed to read remaining keys")
                .into_iter()
                .map(|raw_key| match encoding::deserialize(&raw_key).unwrap() {
                    IndexedDBKeyType::Number(number) => number as i32,
                    other => panic!("Expected numeric key, got {other:?}"),
                })
                .collect()
        }

        assert_eq!(
            remaining_keys_after_delete(3, 8, false, false),
            vec![1, 2, 9, 10]
        );
        assert_eq!(
            remaining_keys_after_delete(3, 8, true, false),
            vec![1, 2, 3, 9, 10]
        );
        assert_eq!(
            remaining_keys_after_delete(3, 8, false, true),
            vec![1, 2, 8, 9, 10]
        );
        assert_eq!(
            remaining_keys_after_delete(3, 8, true, true),
            vec![1, 2, 3, 8, 9, 10]
        );
    }
}
