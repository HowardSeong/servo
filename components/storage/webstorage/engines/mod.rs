/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::webstorage::{OriginEntry, PendingChanges};

pub mod sqlite;

pub trait WebStorageEngine {
    type Error;
    fn load(&self) -> Result<OriginEntry, Self::Error>;
    /// Apply all changes, or none if this fails.
    fn write(&mut self, changes: &PendingChanges) -> Result<(), Self::Error>;
    fn save(&mut self, data: &OriginEntry);
}
