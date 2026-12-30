/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::DataDirectory;
use rusqlite::{Connection, params};
use servo_url::{ImmutableOrigin, ServoUrl};
use std::sync::mpsc;
use storage_traits::worker_registry::{InstalledScript, Operation, Registry};

fn read(db: &Connection, origin: &ImmutableOrigin) -> rusqlite::Result<Vec<InstalledScript>> {
    let mut query =
        db.prepare("SELECT scope,url,source FROM registrations WHERE origin=? ORDER BY rowid")?;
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
            scripts.push(InstalledScript {
                scope,
                url,
                source: row.get(2)?,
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
                    let saved = script.url.origin() == origin && script.scope.origin() == origin &&
                        matches!(script.url.scheme(), "http" | "https") && origin.is_potentially_trustworthy() &&
                        db.execute("INSERT INTO registrations(origin,scope,url,source) VALUES (?,?,?,?)
                            ON CONFLICT(origin,scope) DO UPDATE SET url=excluded.url,source=excluded.source",
                            params![key.as_ref(),script.scope.as_str(),script.url.as_str(),script.source]).is_ok();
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
