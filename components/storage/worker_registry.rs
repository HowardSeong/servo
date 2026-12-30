/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::DataDirectory;
use rusqlite::{Connection, params};
use servo_url::{ImmutableOrigin, ServoUrl};
use std::sync::mpsc;
use storage_traits::worker_registry::{
    ImportKind, ImportedScript, InstalledScript, Operation, Registry,
};

fn read(db: &Connection, origin: &ImmutableOrigin) -> rusqlite::Result<Vec<InstalledScript>> {
    let mut query = db.prepare(
        "SELECT scope,url,source,imports,is_module,import_version FROM registrations WHERE origin=? ORDER BY rowid",
    )?;
    let mut rows = query.query([origin.ascii_serialization().as_ref()])?;
    let mut scripts = vec![];
    while let Some(row) = rows.next()? {
        let (Ok(scope), Ok(url)) = (
            ServoUrl::parse(&row.get::<_, String>(0)?),
            ServoUrl::parse(&row.get::<_, String>(1)?),
        ) else {
            continue;
        };
        if scope.origin() == *origin && url.origin() == *origin {
            let data = row.get_ref(3)?.as_blob()?;
            let imports = match row.get::<_, i64>(5)? {
                // Older script maps contained only JavaScript and no referring URL.
                0 => postcard::from_bytes::<Vec<(ServoUrl, ServoUrl, Vec<u8>, bool)>>(data).map(
                    |items| {
                        items
                            .into_iter()
                            .map(|(request_url, response_url, bytes, muted_errors)| {
                                ImportedScript {
                                    request_url,
                                    response_url,
                                    bytes,
                                    muted_errors,
                                    kind: ImportKind::JavaScript,
                                    referrer: None,
                                }
                            })
                            .collect()
                    },
                ),
                1 => postcard::from_bytes(data),
                _ => continue,
            };
            let Ok(imports) = imports else {
                log::error!("Could not read installed script resource map");
                continue;
            };
            scripts.push(InstalledScript {
                scope,
                url,
                source: row.get(2)?,
                is_module: row.get(4)?,
                imports,
            });
        }
    }
    Ok(scripts)
}

fn open(directory: &DataDirectory) -> Result<Registry, Box<dyn std::error::Error>> {
    let path = directory.path();
    std::fs::create_dir_all(&path)?;
    let db = Connection::open(path.join("service-workers.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS registrations (
        origin TEXT NOT NULL, scope TEXT NOT NULL, url TEXT NOT NULL, source BLOB NOT NULL,
        PRIMARY KEY(origin,scope))",
    )?;
    // Older profiles have just the main script. An empty postcard sequence
    // preserves those registrations without rewriting their code.
    if db.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('registrations') WHERE name='imports'",
        [],
        |row| row.get::<_, i64>(0),
    )? == 0
    {
        db.execute_batch(
            "ALTER TABLE registrations ADD COLUMN imports BLOB NOT NULL DEFAULT X'00'",
        )?;
    }
    if !db.column_exists(None, "registrations", "is_module")? {
        db.execute_batch(
            "ALTER TABLE registrations ADD COLUMN is_module INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    if !db.column_exists(None, "registrations", "import_version")? {
        db.execute_batch(
            "ALTER TABLE registrations ADD COLUMN import_version INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    let mut origins = std::collections::HashSet::new();
    {
        let mut statement = db.prepare("SELECT DISTINCT origin FROM registrations")?;
        for item in statement.query_map([], |row| row.get::<_, String>(0))? {
            if let Ok(url) = ServoUrl::parse(&item?) {
                origins.insert(url.origin());
            }
        }
    }
    let (sender, receiver) = mpsc::channel::<(ImmutableOrigin, Operation)>();
    std::thread::Builder::new().name("ServiceWorkerStorage".into()).spawn(move || {
        for (origin, operation) in receiver {
            let key = origin.ascii_serialization();
            match operation {
                Operation::Read(reply) => {
                    let scripts = read(&db, &origin).unwrap_or_else(|error| {
                        log::error!("Cannot read service worker registrations: {error}");
                        Vec::new()
                    });
                    let _ = reply.send(scripts);
                },
                Operation::Save(script, reply) => {
                    let saved = script.url.origin() == origin
                        && script.scope.origin() == origin
                        && matches!(script.url.scheme(), "http" | "https")
                        && origin.is_potentially_trustworthy()
                        && postcard::to_stdvec(&script.imports).is_ok_and(|imports| {
                            db.execute(
                                "INSERT INTO registrations(origin,scope,url,source,imports,is_module,import_version) VALUES (?,?,?,?,?,?,1)
                                ON CONFLICT(origin,scope) DO UPDATE SET url=excluded.url,source=excluded.source,imports=excluded.imports,is_module=excluded.is_module,import_version=excluded.import_version",
                                params![key.as_ref(),script.scope.as_str(),script.url.as_str(),script.source,imports,script.is_module],
                            ).is_ok()
                        });
                    let _ = reply.send(saved);
                },
                Operation::Remove(scope, reply) => {
                    let removed = scope.origin() == origin && db.execute(
                        "DELETE FROM registrations WHERE origin=? AND scope=?",params![key.as_ref(),scope.as_str()]).is_ok();
                    let _ = reply.send(removed);
                },
            }
        }
    })?;
    Ok(Registry { origins, sender })
}

pub fn start(directory: &DataDirectory) -> Option<Registry> {
    open(directory)
        .map_err(|error| log::error!("Cannot open service worker registry: {error}"))
        .ok()
}
