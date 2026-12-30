/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::NavigationDestinationBinding::NavigationDestinationMethods;
use crate::dom::bindings::codegen::Bindings::NavigationHistoryEntryBinding::NavigationHistoryEntryMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::navigationhistoryentry::NavigationHistoryEntry;
use crate::dom::window::Window;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::rust::MutableHandleValue;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_constellation_traits::StructuredSerializedData;

#[dom_struct]
pub(crate) struct NavigationDestination {
    reflector: Reflector,
    key: DOMString,
    id: DOMString,
    url: String,
    index: i64,
    same_document: bool,
    #[no_trace]
    state: Option<StructuredSerializedData>,
}

impl NavigationDestination {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        url: String,
        same_document: bool,
        entry: Option<&NavigationHistoryEntry>,
        state: Option<StructuredSerializedData>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                key: entry.map(|e| e.Key()).unwrap_or_default(),
                id: entry.map(|e| e.Id()).unwrap_or_default(),
                index: entry.map(|e| e.Index()).unwrap_or(-1),
                url,
                same_document,
                state,
            }),
            window,
        )
    }
}

impl NavigationDestinationMethods<crate::DomTypeHolder> for NavigationDestination {
    fn Key(&self) -> DOMString {
        self.key.clone()
    }
    fn Id(&self) -> DOMString {
        self.id.clone()
    }
    fn Index(&self) -> i64 {
        self.index
    }
    fn Url(&self) -> USVString {
        USVString(self.url.clone())
    }
    fn SameDocument(&self) -> bool {
        self.same_document
    }
    fn GetState(&self, cx: &mut JSContext, mut result: MutableHandleValue) -> Fallible<()> {
        if let Some(data) = &self.state {
            structuredclone::read(cx, &self.global(), data.clone_for_broadcast(), result)?;
        } else {
            result.set(UndefinedValue());
        }
        Ok(())
    }
}
