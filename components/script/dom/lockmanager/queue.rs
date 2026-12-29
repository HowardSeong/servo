/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! In-process origin queues shared by Rook windows and workers. Only task
//! senders cross script threads; the callback and its promise stay in their realm.

use crate::dom::bindings::codegen::Bindings::LockManagerBinding::{
    LockInfo, LockManagerSnapshot, LockMode,
};
use servo_url::ImmutableOrigin;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

type Queues = HashMap<(ImmutableOrigin, Arc<[u16]>), Queue>;
static QUEUES: LazyLock<Mutex<Queues>> = LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Copy)]
pub(super) enum Decision {
    Grant,
    Unavailable,
    Revoked,
}

pub(super) struct Entry {
    pub id: u64,
    pub client: String,
    pub mode: LockMode,
    pub notify: Box<dyn Fn(Decision) + Send>,
}

#[derive(Default)]
struct Queue {
    held: Vec<Entry>,
    waiting: VecDeque<Entry>,
}

impl Queue {
    fn compatible(&self, mode: LockMode) -> bool {
        self.held
            .first()
            .is_none_or(|first| first.mode == LockMode::Shared && mode == LockMode::Shared)
    }

    fn grant_waiters(&mut self) {
        while self
            .waiting
            .front()
            .is_some_and(|entry| self.compatible(entry.mode))
        {
            let entry = self.waiting.pop_front().unwrap();
            (entry.notify)(Decision::Grant);
            self.held.push(entry);
        }
    }
}

pub(super) fn request(
    origin: ImmutableOrigin,
    name: Arc<[u16]>,
    entry: Entry,
    if_available: bool,
    steal: bool,
) {
    let mut queues = QUEUES.lock().unwrap();
    let queue = queues.entry((origin, name)).or_default();
    if steal {
        for held in queue.held.drain(..) {
            (held.notify)(Decision::Revoked);
        }
        queue.waiting.push_front(entry);
    } else if if_available && (!queue.waiting.is_empty() || !queue.compatible(entry.mode)) {
        (entry.notify)(Decision::Unavailable);
        return;
    } else {
        queue.waiting.push_back(entry);
    }
    queue.grant_waiters();
}

pub(super) fn remove_matching(matches: impl Fn(&Entry) -> bool) {
    QUEUES.lock().unwrap().retain(|_, queue| {
        queue.held.retain(|entry| !matches(entry));
        queue.waiting.retain(|entry| !matches(entry));
        queue.grant_waiters();
        !queue.held.is_empty() || !queue.waiting.is_empty()
    });
}

pub(super) fn snapshot(origin: &ImmutableOrigin) -> LockManagerSnapshot {
    let mut held = vec![];
    let mut pending = vec![];
    let queues = QUEUES.lock().unwrap();
    for ((key, name), queue) in queues.iter() {
        if origin != key {
            continue;
        }
        let info = |entry: &Entry| LockInfo {
            name: Some(crate::dom::bindings::str::DOMString::from_code_units(name)),
            mode: Some(entry.mode),
            clientId: Some(entry.client.clone().into()),
        };
        held.extend(queue.held.iter().map(info));
        pending.extend(queue.waiting.iter().map(info));
    }
    LockManagerSnapshot {
        held: Some(held),
        pending: Some(pending),
    }
}
