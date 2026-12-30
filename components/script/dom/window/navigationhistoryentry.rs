/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::NavigationHistoryEntryBinding::NavigationHistoryEntryMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::eventtarget::EventTarget;
use crate::dom::window::Window;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::rust::MutableHandleValue;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use servo_base::id::HistoryStateId;
use servo_constellation_traits::StructuredSerializedData;
use std::cell::Cell;
use uuid::Uuid;

#[dom_struct]
pub(crate) struct NavigationHistoryEntry {
    target: EventTarget,
    key: String,
    id: String,
    url: Option<String>,
    same_document: bool,
    index: Cell<i64>,
    #[no_trace]
    state_id: Option<HistoryStateId>,
    // Navigation API state is independent from history.state.
    #[no_trace]
    state: DomRefCell<Option<StructuredSerializedData>>,
}

impl NavigationHistoryEntry {
    pub(crate) fn key(&self) -> String {
        self.key.clone()
    }
    pub(crate) fn detach(&self) {
        self.index.set(-1);
    }
    pub(crate) fn state_id(&self) -> Option<HistoryStateId> {
        self.state_id
    }
    pub(crate) fn copy_state_from(&self, from: &Self) {
        *self.state.borrow_mut() = from
            .state
            .borrow()
            .as_ref()
            .map(StructuredSerializedData::clone_for_broadcast);
    }
    pub(crate) fn cloned_state(&self) -> Option<StructuredSerializedData> {
        self.state
            .borrow()
            .as_ref()
            .map(StructuredSerializedData::clone_for_broadcast)
    }
    pub(crate) fn set_state(&self, state: StructuredSerializedData) {
        *self.state.borrow_mut() = Some(state);
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        index: usize,
        key: Option<String>,
        state_id: Option<HistoryStateId>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                key: key.unwrap_or_else(|| Uuid::new_v4().to_string()),
                id: Uuid::new_v4().to_string(),
                url: Some(window.Document().url().into_string()),
                same_document: true,
                index: Cell::new(index as i64),
                state_id,
                state: DomRefCell::new(None),
            }),
            window,
        )
    }
    fn active(&self) -> bool {
        self.global().as_window().Document().is_fully_active()
    }
}

impl NavigationHistoryEntryMethods<crate::DomTypeHolder> for NavigationHistoryEntry {
    fn Key(&self) -> DOMString {
        if self.active() {
            self.key.clone().into()
        } else {
            DOMString::new()
        }
    }
    fn Id(&self) -> DOMString {
        if self.active() {
            self.id.clone().into()
        } else {
            DOMString::new()
        }
    }
    fn GetUrl(&self) -> Option<USVString> {
        if self.active() {
            self.url.clone().map(USVString)
        } else {
            Some(USVString(String::new()))
        }
    }
    fn Index(&self) -> i64 {
        if self.active() { self.index.get() } else { -1 }
    }
    fn SameDocument(&self) -> bool {
        self.same_document && self.active()
    }
    fn GetState(&self, cx: &mut JSContext, mut result: MutableHandleValue) -> Fallible<()> {
        if self.active()
            && let Some(data) = self
                .state
                .borrow()
                .as_ref()
                .map(StructuredSerializedData::clone_for_broadcast)
        {
            structuredclone::read(cx, &self.global(), data, result)?;
        } else {
            result.set(UndefinedValue());
        }
        Ok(())
    }
    event_handler!(dispose, GetOndispose, SetOndispose);
}

/// Contains only owned data. No JS objects are shared across document realms.
#[derive(MallocSizeOf)]
pub(crate) struct EntrySnapshot {
    key: String,
    id: String,
    url: Option<String>,
    state_id: Option<HistoryStateId>,
    state: Option<StructuredSerializedData>,
    same_document: bool,
}

impl NavigationHistoryEntry {
    pub(crate) fn belongs_to_document(&self) -> bool {
        self.same_document
    }

    pub(crate) fn snapshot(&self, reload: bool, hide_url: bool) -> EntrySnapshot {
        EntrySnapshot {
            key: self.key.clone(),
            id: self.id.clone(),
            url: if hide_url { None } else { self.url.clone() },
            state_id: self.state_id,
            state: self.cloned_state(),
            same_document: reload && self.same_document,
        }
    }

    pub(crate) fn restore(
        cx: &mut JSContext,
        window: &Window,
        index: usize,
        entry: EntrySnapshot,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                key: entry.key,
                id: entry.id,
                url: entry.url,
                same_document: entry.same_document,
                index: Cell::new(index as i64),
                state_id: entry.state_id,
                state: DomRefCell::new(entry.state),
            }),
            window,
        )
    }
}

impl EntrySnapshot {
    pub(crate) fn destination(key: Option<String>) -> Self {
        Self {
            url: None,
            key: key.unwrap_or_else(|| Uuid::new_v4().to_string()),
            id: Uuid::new_v4().to_string(),
            same_document: true,
            state: None,
            state_id: None,
        }
    }

    pub(crate) fn set_final_url(&mut self, url: String) {
        self.url = Some(url);
    }
}
