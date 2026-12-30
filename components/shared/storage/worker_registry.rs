/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashSet;
use std::sync::mpsc;

use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericCallback, GenericSender};
use servo_url::{ImmutableOrigin, ServoUrl};

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, malloc_size_of_derive::MallocSizeOf,
)]
pub enum ImportKind {
    JavaScript,
    Json,
    Text,
}

#[derive(Clone, Debug, Deserialize, Serialize, malloc_size_of_derive::MallocSizeOf)]
pub struct ImportedScript {
    pub kind: ImportKind,
    pub referrer: Option<ServoUrl>,
    pub request_url: ServoUrl,
    pub response_url: ServoUrl,
    pub bytes: Vec<u8>,
    pub muted_errors: bool,
}

#[derive(Deserialize, Serialize)]
pub struct InstalledScript {
    pub is_module: bool,
    pub scope: ServoUrl,
    pub url: ServoUrl,
    pub source: Vec<u8>,
    pub imports: Vec<ImportedScript>,
}

#[derive(Deserialize, Serialize)]
pub enum Operation {
    Read(GenericSender<Vec<InstalledScript>>),
    Save(InstalledScript, GenericSender<bool>),
    Remove(ServoUrl, GenericSender<bool>),
}

// Only the constellation owns the unscoped sender. Bind the origin before
// passing the endpoint to a manager in another process.
pub struct Registry {
    pub origins: HashSet<ImmutableOrigin>,
    pub sender: mpsc::Sender<(ImmutableOrigin, Operation)>,
}

impl Registry {
    pub fn for_origin(&self, origin: ImmutableOrigin) -> Option<GenericCallback<Operation>> {
        let sender = self.sender.clone();
        GenericCallback::new(move |message| {
            if let Ok(operation) = message {
                let _ = sender.send((origin.clone(), operation));
            }
        })
        .ok()
    }
}
