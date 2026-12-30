/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::path::Path;
use std::sync::Arc;

use http::{HeaderMap, HeaderName, HeaderValue};
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::http_status::HttpStatus;
use net_traits::request::{
    CacheMode, CredentialsMode, Destination, RedirectMode, Referrer, RequestBuilder, RequestMode,
};
use net_traits::response::{Response, ResponseBody, ResponseType};
use net_traits::{ReferrerPolicy, ResourceFetchTiming, ResourceTimingType};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use servo_url::{ImmutableOrigin, ServoUrl};
use storage_traits::cache_storage::{CacheName, CachedResponse};

use super::{CacheEntry, CacheId, CacheReference, RequestResponseList, StorageEngine};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Headers = Vec<(String, Vec<u8>)>;

fn headers(map: &HeaderMap) -> Headers {
    map.iter()
        .map(|(key, value)| (key.to_string(), value.as_bytes().to_vec()))
        .collect()
}

fn restore_headers(fields: Headers) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (key, value) in fields {
        map.try_append(
            HeaderName::from_bytes(key.as_bytes())?,
            HeaderValue::from_bytes(&value)?,
        )?;
    }
    Ok(map)
}

// Persist web-visible request fields and the underlying response. Live worker
// identities, IPC handles, request clients and timing data belong to one run.
#[derive(Serialize, Deserialize)]
struct Record {
    url: ServoUrl,
    request_headers: Headers,
    mode: RequestMode,
    credentials: CredentialsMode,
    redirect: RedirectMode,
    cache: CacheMode,
    referrer: Referrer,
    policy: ReferrerPolicy,
    destination: Destination,
    integrity: String,
    keep_alive: bool,
    response_type: ResponseType,
    response_url: Option<ServoUrl>,
    urls: Vec<ServoUrl>,
    status: HttpStatus,
    response_headers: Headers,
    exposed: Vec<String>,
    body: ResponseBody,
}

impl Record {
    fn encode((request, cached): &(RequestBuilder, CachedResponse)) -> Result<Vec<u8>> {
        let response = cached.response.actual_response();
        let record = Self {
            url: request.url.url(),
            request_headers: headers(&request.headers),
            mode: request.mode.clone(),
            credentials: request.credentials_mode,
            redirect: request.redirect_mode,
            cache: request.cache_mode,
            referrer: request.referrer.clone(),
            policy: request.referrer_policy,
            destination: request.destination,
            integrity: request.integrity_metadata.clone(),
            keep_alive: request.keep_alive,
            response_type: cached.response.response_type.clone(),
            response_url: response.url().cloned(),
            urls: response.url_list.clone(),
            status: response.status.clone(),
            response_headers: headers(&response.headers),
            exposed: response.cors_exposed_header_name_list.clone(),
            body: response.body.lock().clone(),
        };
        Ok(postcard::to_stdvec(&record)?)
    }

    fn decode(bytes: &[u8]) -> Result<(RequestBuilder, CachedResponse)> {
        let record: Self = postcard::from_bytes(bytes)?;
        if !matches!(record.url.scheme(), "http" | "https") {
            return Err("invalid cache key".into());
        }
        let mut request = RequestBuilder::new(
            None,
            UrlWithBlobClaim::from_url_without_having_claimed_blob(record.url),
            record.referrer,
        );
        request.headers = restore_headers(record.request_headers)?;
        request.mode = record.mode;
        request.credentials_mode = record.credentials;
        request.redirect_mode = record.redirect;
        request.cache_mode = record.cache;
        request.referrer_policy = record.policy;
        request.destination = record.destination;
        request.integrity_metadata = record.integrity;
        request.keep_alive = record.keep_alive;
        let mut response = Response::new_with_url(
            record.response_url,
            ResourceFetchTiming::new(ResourceTimingType::None),
        );
        response.url_list = record.urls;
        response.status = record.status;
        response.headers = restore_headers(record.response_headers)?;
        response.cors_exposed_header_name_list = record.exposed;
        *response.body.lock() = record.body;
        response = match record.response_type {
            ResponseType::Default => response,
            ResponseType::Error(error) => Response::network_error(error),
            filter => response.to_filtered(filter),
        };
        Ok((
            request,
            CachedResponse {
                response: Box::new(response),
                opaque_body: None,
            },
        ))
    }
}

pub(super) struct Store(Connection);

impl Store {
    pub(super) fn open(directory: &Path, engine: &mut StorageEngine) -> Result<Self> {
        std::fs::create_dir_all(directory)?;
        let connection = Connection::open(directory.join("cache-storage.sqlite"))?;
        connection.execute_batch("PRAGMA foreign_keys = ON;
            CREATE TABLE IF NOT EXISTS caches_v1 (
                id INTEGER PRIMARY KEY AUTOINCREMENT, origin TEXT NOT NULL, name BLOB NOT NULL,
                UNIQUE(origin, name));
            CREATE TABLE IF NOT EXISTS entries_v1 (
                id INTEGER PRIMARY KEY, cache INTEGER NOT NULL REFERENCES caches_v1(id) ON DELETE CASCADE,
                record BLOB NOT NULL);
            CREATE INDEX IF NOT EXISTS entries_by_cache_v1 ON entries_v1(cache);")?;
        {
            let mut names =
                connection.prepare("SELECT id,origin,name FROM caches_v1 ORDER BY id")?;
            let mut rows = names.query([])?;
            while let Some(row) = rows.next()? {
                let key: i64 = row.get(0)?;
                let origin = ServoUrl::parse(&row.get::<_, String>(1)?)?.origin();
                let name: CacheName =
                    postcard::from_bytes::<Vec<u16>>(&row.get::<_, Vec<u8>>(2)?)?.into();
                let id = CacheId(engine.next_cache_id);
                engine.next_cache_id += 1;
                engine.caches.insert(
                    id,
                    RequestResponseList {
                        key: Some(key),
                        loaded: false,
                        list: Vec::new(),
                    },
                );
                engine.caches_by_origin.entry(origin).or_default().insert(
                    name,
                    Arc::new(CacheReference {
                        id,
                        events: engine.events.clone(),
                    }),
                );
            }
        }
        Ok(Self(connection))
    }

    pub(super) fn read(&self, key: i64) -> Result<Vec<CacheEntry>> {
        let mut entries = self
            .0
            .prepare("SELECT id,record FROM entries_v1 WHERE cache=? ORDER BY id")?;
        let mut items = entries.query([key])?;
        let mut list = Vec::new();
        while let Some(item) = items.next()? {
            let pair = Record::decode(item.get_ref(1)?.as_blob()?)?;
            list.push(CacheEntry {
                key: Some(item.get(0)?),
                pair: Arc::new(pair),
            });
        }
        Ok(list)
    }

    pub(super) fn create(&self, origin: &ImmutableOrigin, name: &[u16]) -> Result<i64> {
        let origin = origin.ascii_serialization();
        self.0.execute(
            "INSERT INTO caches_v1(origin,name) VALUES (?,?)",
            params![origin.as_ref(), postcard::to_stdvec(name)?],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    pub(super) fn delete(&self, key: i64) -> Result<()> {
        self.0.execute("DELETE FROM caches_v1 WHERE id=?", [key])?;
        Ok(())
    }

    pub(super) fn commit(
        &mut self,
        cache: i64,
        old: &[CacheEntry],
        current: &mut [CacheEntry],
    ) -> Result<()> {
        // Batch operations retain an ordered subsequence and append new entries.
        let tx = self.0.transaction()?;
        let mut survivors = current.iter().filter_map(|entry| entry.key).peekable();
        for key in old.iter().filter_map(|entry| entry.key) {
            if survivors.next_if_eq(&key).is_none() {
                tx.execute(
                    "DELETE FROM entries_v1 WHERE cache=? AND id=?",
                    params![cache, key],
                )?;
            }
        }
        for entry in current.iter_mut().filter(|entry| entry.key.is_none()) {
            tx.execute(
                "INSERT INTO entries_v1(cache,record) VALUES (?,?)",
                params![cache, Record::encode(&entry.pair)?],
            )?;
            entry.key = Some(tx.last_insert_rowid());
        }
        tx.commit()?;
        Ok(())
    }
}
