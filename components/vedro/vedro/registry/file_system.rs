/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Origin-private file system. Names are data in the default storage bucket,
//! never paths passed to the OS. A NULL payload represents a directory.
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use vedro_types::{
    FileSystemError as Error, FileSystemRequest as Request, FileSystemResponse as Response,
};

pub(super) fn init(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS private_entries (
            bucket INTEGER NOT NULL REFERENCES buckets(id) ON DELETE CASCADE,
            path TEXT NOT NULL, data BLOB, modified INTEGER NOT NULL,
            PRIMARY KEY(bucket, path)
        ) WITHOUT ROWID;",
    )
}

pub(super) fn usage(tx: &Transaction, bucket: i64) -> rusqlite::Result<u64> {
    tx.query_row(
        "SELECT COALESCE(SUM(length(CAST(path AS BLOB)) + COALESCE(length(data), 0)), 0)
         FROM private_entries WHERE bucket=?1",
        [bucket],
        |row| row.get(0),
    )
}

fn kind(tx: &Transaction, bucket: i64, path: &str) -> Result<Option<bool>, Error> {
    if path.is_empty() {
        return Ok(Some(true));
    }
    tx.query_row(
        "SELECT data IS NULL FROM private_entries WHERE bucket=?1 AND path=?2",
        params![bucket, path],
        |row| row.get(0),
    )
    .optional()
    .map_err(|_| Error::Storage)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn execute(
    tx: &Transaction,
    bucket: i64,
    operation: Request,
) -> Result<Response, Error> {
    let path = match &operation {
        Request::Discard { .. } => return Ok(Response::Done),
        Request::Open {
            path,
            directory: true,
            ..
        } if path.is_empty() => {
            return Ok(Response::Handle {
                path: String::new(),
                directory: true,
            });
        },
        Request::ValidateSource { path, .. }
        | Request::List(path)
        | Request::CreateWritable { path, .. }
        | Request::Open { path, .. }
        | Request::Read(path)
        | Request::Remove { path, .. }
        | Request::Replace { path, .. } => path,
    };
    if !path.is_empty()
        && path
            .split('/')
            .any(|name| matches!(name, "" | "." | "..") || name.contains(['\\', '\0']))
    {
        return Err(Error::InvalidName);
    }
    let existing = kind(tx, bucket, path)?;
    let check_quota = |increase: u64| -> Result<(), Error> {
        let quota = super::storage_quota_for_bucket(bucket, tx).map_err(|_| Error::Storage)?;
        let used = super::storage_usage_for_bucket(bucket, tx).map_err(|_| Error::Storage)?;
        if increase > quota.saturating_sub(used) {
            return Err(Error::Quota);
        }
        Ok(())
    };
    match operation {
        Request::Discard { .. } => Ok(Response::Done),
        Request::ValidateSource { .. } => {
            if existing != Some(false) {
                return Err(Error::NotFound);
            }
            Ok(Response::Done)
        },
        Request::Open {
            path,
            directory,
            create,
        } => {
            if let Some(is_directory) = existing {
                if is_directory != directory {
                    return Err(Error::TypeMismatch);
                }
            } else {
                let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
                if !create || kind(tx, bucket, parent)? != Some(true) {
                    return Err(Error::NotFound);
                }
                check_quota(path.len() as u64)?;
                tx.execute(
                    "INSERT INTO private_entries VALUES (?1, ?2, ?3, ?4)",
                    params![bucket, path, (!directory).then(Vec::<u8>::new), now()],
                )
                .map_err(|_| Error::Storage)?;
            }
            Ok(Response::Handle { path, directory })
        },
        Request::List(path) => {
            if !existing.ok_or(Error::NotFound)? {
                return Err(Error::TypeMismatch);
            }
            let prefix = if path.is_empty() {
                path
            } else {
                format!("{path}/")
            };
            let mut stmt = tx
                .prepare(
                    "SELECT path, data IS NULL FROM private_entries
                 WHERE bucket=?1 AND instr(path, ?2)=1
                 AND instr(substr(path, length(?2)+1), '/')=0 ORDER BY path",
                )
                .map_err(|_| Error::Storage)?;
            let entries = stmt
                .query_map(params![bucket, prefix], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                .map_err(|_| Error::Storage)?;
            Ok(Response::Entries(entries))
        },
        Request::CreateWritable {
            path, keep, writer, ..
        } => {
            if existing.ok_or(Error::NotFound)? {
                return Err(Error::TypeMismatch);
            }
            let bytes = if keep {
                tx.query_row(
                    "SELECT data FROM private_entries WHERE bucket=?1 AND path=?2",
                    params![bucket, path],
                    |row| row.get(0),
                )
                .map_err(|_| Error::Storage)?
            } else {
                Vec::new()
            };
            Ok(Response::Writable {
                path,
                bytes,
                writer,
            })
        },
        Request::Read(path) => {
            if existing.ok_or(Error::NotFound)? {
                return Err(Error::TypeMismatch);
            }
            let (bytes, modified) = tx
                .query_row(
                    "SELECT data, modified FROM private_entries WHERE bucket=?1 AND path=?2",
                    params![bucket, path],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|_| Error::Storage)?;
            Ok(Response::File {
                path,
                bytes,
                modified,
            })
        },
        Request::Remove { path, .. } if path.is_empty() => {
            tx.execute("DELETE FROM private_entries WHERE bucket=?1", [bucket])
                .map_err(|_| Error::Storage)?;
            Ok(Response::Done)
        },
        Request::Remove { path, recursive } => {
            if existing.ok_or(Error::NotFound)? {
                // instr matches literal names, including SQL wildcard characters.
                let count = tx
                    .execute(
                        "DELETE FROM private_entries WHERE bucket=?1 AND instr(path, ?2)=1",
                        params![bucket, format!("{path}/")],
                    )
                    .map_err(|_| Error::Storage)?;
                // The caller rolls back the entire transaction on error.
                if count != 0 && !recursive {
                    return Err(Error::NotEmpty);
                }
            }
            tx.execute(
                "DELETE FROM private_entries WHERE bucket=?1 AND path=?2",
                params![bucket, path],
            )
            .map_err(|_| Error::Storage)?;
            Ok(Response::Done)
        },
        Request::Replace { path, bytes, .. } => {
            if existing.ok_or(Error::NotFound)? {
                return Err(Error::TypeMismatch);
            }
            let size: u64 = tx
                .query_row(
                    "SELECT length(data) FROM private_entries WHERE bucket=?1 AND path=?2",
                    params![bucket, path],
                    |row| row.get(0),
                )
                .map_err(|_| Error::Storage)?;
            check_quota((bytes.len() as u64).saturating_sub(size))?;
            tx.execute(
                "UPDATE private_entries SET data=?3, modified=?4 WHERE bucket=?1 AND path=?2",
                params![bucket, path, bytes, now()],
            )
            .map_err(|_| Error::Storage)?;
            Ok(Response::Done)
        },
    }
}
