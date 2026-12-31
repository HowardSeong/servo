/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Handing responses that the HTML parser has requested ahead of time to the elements that
//! need them.
//!
//! The parser requests scripts, stylesheets and images as soon as it sees their tags, while the
//! elements for them are often created only a moment later. The response is thus usually not in
//! the HTTP cache yet when the element requests it, and might not be allowed to be there or to
//! be used without revalidation.

use std::sync::Arc;
use std::time::Duration;

use headers::HeaderMapExt;
use http::{Method, StatusCode};
use net_traits::request::{CacheMode, PreloadKey, Request, RequestBuilder, RequestId};
use net_traits::response::{Response, ResponseBody};
use net_traits::{ResourceFetchTiming, ResourceFetchTimingContainer};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use servo_base::id::PipelineId;
use tokio::sync::watch;

use crate::fetch::methods::CancellationListener;

/// How long a complete response is available to the document that it was requested for.
const LIFETIME: Duration = Duration::from_secs(10);

type Key = (PipelineId, PreloadKey);

/// A request that was sent by the parser of a document ahead of time.
pub struct Prefetch {
    request_id: RequestId,
    cache_mode: CacheMode,
    response: Mutex<Option<(Response, ResourceFetchTimingContainer)>>,
    is_finished: watch::Sender<bool>,
}

impl Prefetch {
    /// Remember the response to the request as it came from the network or from the cache. Its
    /// body can still be incomplete.
    pub(crate) fn set_response(
        &self,
        request: &Request,
        response: &Response,
        timing: &ResourceFetchTimingContainer,
    ) {
        if self.request_id != request.id || *self.is_finished.borrow() {
            return;
        }
        if request.redirect_count == 0 && response.status == StatusCode::OK {
            *self.response.lock() = Some((response.clone(), timing.clone()));
        } else {
            // Do not let others wait for something that they cannot use.
            self.response.lock().take();
            self.is_finished.send_replace(true);
        }
    }

    fn finish(&self) {
        let mut response = self.response.lock();
        let is_complete = response
            .as_ref()
            .is_some_and(|(response, _)| matches!(*response.body.lock(), ResponseBody::Done(_)));
        if !is_complete {
            *response = None;
        }
        drop(response);
        self.is_finished.send_replace(true);
    }
}

/// The requests that were sent ahead of time and whose response has not been used yet.
#[derive(Default)]
pub struct Prefetches(Mutex<FxHashMap<Key, Arc<Prefetch>>>);

impl Prefetches {
    pub(crate) fn add(&self, request: &RequestBuilder) -> Option<Arc<Prefetch>> {
        let key = (request.pipeline_id?, PreloadKey::new(request));
        let prefetch = Arc::new(Prefetch {
            request_id: request.id,
            cache_mode: request.cache_mode,
            response: Default::default(),
            is_finished: watch::Sender::new(false),
        });
        self.0.lock().insert(key, prefetch.clone());
        Some(prefetch)
    }

    /// Mark a request as finished and forget about it after a while.
    pub(crate) async fn finish(&self, prefetch: Arc<Prefetch>) {
        prefetch.finish();
        tokio::time::sleep(LIFETIME).await;
        self.0
            .lock()
            .retain(|_, other| !Arc::ptr_eq(&prefetch, other));
    }

    /// Wait for the response if the same document has requested the same resource ahead of
    /// time. Each response is only used once, like the entries of the map of preloaded resources.
    pub(crate) async fn take(
        &self,
        request: &Request,
        timing: &ResourceFetchTimingContainer,
        cancellation_listener: Arc<CancellationListener>,
    ) -> Option<Response> {
        if request.method != Method::GET ||
            request.body.is_some() ||
            request.redirect_count != 0 ||
            request.headers.typed_get::<headers::Range>().is_some()
        {
            return None;
        }
        let key = (
            request.pipeline_id?,
            PreloadKey {
                url: request.url(),
                destination: request.destination,
                mode: request.mode.clone(),
                credentials_mode: request.credentials_mode,
            },
        );
        let prefetch = {
            let mut prefetches = self.0.lock();
            let prefetch = prefetches.get(&key)?;
            if prefetch.request_id == request.id || prefetch.cache_mode != request.cache_mode {
                return None;
            }
            prefetches.remove(&key)?
        };

        let mut is_finished = prefetch.is_finished.subscribe();
        tokio::select! {
            _ = cancellation_listener.cancellation_notified() => return None,
            result = async { is_finished.wait_for(|finished| *finished).await.map(drop) } => {
                result.ok()?
            },
        }

        let (prefetched, prefetch_timing) = prefetch.response.lock().take()?;
        // Report when the resource was really loaded.
        let prefetch_timing = prefetch_timing.inner().clone();
        let mut timing = timing.inner();
        timing.start_time = prefetch_timing.start_time;
        timing.fetch_start = prefetch_timing.fetch_start;
        timing.request_start = prefetch_timing.request_start;
        timing.response_start = prefetch_timing.response_start;
        timing.response_end = prefetch_timing.response_end;
        drop(timing);

        let mut response = Response::new(
            request.current_url(),
            ResourceFetchTiming::new(request.timing_type()),
        );
        response.headers = prefetched.headers;
        response.status = prefetched.status;
        response.body = prefetched.body;
        response.cache_state = prefetched.cache_state;
        response.tls_security_info = prefetched.tls_security_info;
        response.location_url = prefetched.location_url;
        response.aborted = prefetched.aborted;
        response.referrer = request.referrer.to_url().cloned();
        response.referrer_policy = request.referrer_policy;
        Some(response)
    }
}
