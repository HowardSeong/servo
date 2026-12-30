/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Adapted from:
// https://github.com/mozilla-firefox/firefox/blob/ee102e926521b3e460293b0aea6b54b1a03f6f74/dom/indexedDB/DBSchema.cpp#L78

pub(crate) fn create_tables(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    const DATABASE: &str = r#"
create table database (
    name    varchar          not null
        primary key,
    origin  varchar          not null,
    version bigint default 0 not null
) WITHOUT ROWID;"#;
    conn.execute(DATABASE, [])?;

    const OBJECT_STORE: &str = r#"
create table object_store (
    id             integer               not null
        primary key autoincrement,
    name           varchar               not null
        unique,
    key_path       varbinary_blob,
    auto_increment integer default FALSE not null
);"#;
    conn.execute(OBJECT_STORE, [])?;

    const OBJECT_DATA: &str = r#"
create table object_data (
    object_store_id integer not null
        references object_store,
    key             blob    not null,
    data            blob    not null,
    constraint "pk-object_data"
        primary key (object_store_id, key)
) WITHOUT ROWID;"#;
    conn.execute(OBJECT_DATA, [])?;

    const OBJECT_STORE_INDEX: &str = r#"
create table object_store_index (
    id                integer        not null
    primary key autoincrement,
    object_store_id   integer        not null
    references object_store,
    name              varchar        not null,
    key_path          varbinary_blob not null,
    unique_index      boolean        not null,
    multi_entry_index boolean        not null,
    unique(object_store_id, name)
);"#;
    conn.execute(OBJECT_STORE_INDEX, [])?;

    const INDEX_DATA: &str = r#"
CREATE TABLE index_data (
    index_id INTEGER NOT NULL,
    value BLOB NOT NULL,
    object_data_key BLOB NOT NULL,
    object_store_id INTEGER NOT NULL,
    value_locale BLOB,
    PRIMARY KEY (index_id, value, object_data_key)
    FOREIGN KEY (index_id) REFERENCES object_store_index(id),
    FOREIGN KEY (object_store_id, object_data_key)
    REFERENCES object_data(object_store_id, key)
) WITHOUT ROWID;"#;
    conn.execute(INDEX_DATA, [])?;

    const UNIQUE_INDEX_DATA: &str = r#"
CREATE TABLE unique_index_data (
    index_id INTEGER NOT NULL,
    value BLOB NOT NULL,
    object_store_id INTEGER NOT NULL,
    object_data_key BLOB NOT NULL,
    value_locale BLOB,
    PRIMARY KEY (index_id, value),
    FOREIGN KEY (index_id) REFERENCES object_store_index(id),
    FOREIGN KEY (object_store_id, object_data_key)
    REFERENCES object_data(object_store_id, key)
) WITHOUT ROWID;"#;
    conn.execute(UNIQUE_INDEX_DATA, [])?;
    Ok(())
}

/// Install on both new and existing databases. Cleaning up as part of the
/// affected statement also handles range deletes, clear and replaced rows.
pub(super) fn install_index_cleanup(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    // An older database or an index created after writes can have records
    // without materialized keys. Track those rows even if the index key path
    // later turns out to be missing. Never exclude them from lookups.
    let transaction = conn.unchecked_transaction()?;
    let conn = &transaction;
    if !conn.table_exists(None, "pending_index_keys")? {
        conn.execute_batch(
            "CREATE TABLE pending_index_keys (
                 index_id INTEGER NOT NULL,
                 object_data_key BLOB NOT NULL,
                 PRIMARY KEY(index_id, object_data_key)
             ) WITHOUT ROWID;
             INSERT INTO pending_index_keys
                 SELECT i.id, d.key FROM object_store_index i
                 JOIN object_data d ON i.object_store_id = d.object_store_id;
             CREATE TRIGGER pend_existing_keys AFTER INSERT ON object_store_index BEGIN
                 INSERT INTO pending_index_keys SELECT NEW.id, key FROM object_data
                 WHERE object_store_id = NEW.object_store_id;
             END;
             CREATE TRIGGER remove_pending_index BEFORE DELETE ON object_store_index BEGIN
                 DELETE FROM pending_index_keys WHERE index_id = OLD.id;
             END;
             CREATE TRIGGER remove_pending_record BEFORE DELETE ON object_data BEGIN
                 DELETE FROM pending_index_keys WHERE object_data_key = OLD.key AND index_id IN
                     (SELECT id FROM object_store_index WHERE object_store_id = OLD.object_store_id);
             END;"
        )?;
        for event in ["INSERT", "UPDATE"] {
            conn.execute_batch(&format!(
                "CREATE TRIGGER pend_record_{event} AFTER {event} ON object_data BEGIN
                     INSERT OR IGNORE INTO pending_index_keys SELECT id, NEW.key
                     FROM object_store_index WHERE object_store_id = NEW.object_store_id;
                 END;"
            ))?;
        }
    }
    for table in ["index_data", "unique_index_data"] {
        conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS {table}_by_record ON {table}(object_store_id, object_data_key);
             CREATE TRIGGER IF NOT EXISTS {table}_drop_index BEFORE DELETE ON object_store_index
             BEGIN
               DELETE FROM {table} WHERE index_id = OLD.id;
             END;"
        ))?;
        for event in ["DELETE", "UPDATE"] {
            conn.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS {table}_record_{event} BEFORE {event} ON object_data
                 BEGIN
                   DELETE FROM {table} WHERE object_store_id = OLD.object_store_id AND object_data_key = OLD.key;
                 END;"
            ))?;
        }
    }
    transaction.commit()
}
