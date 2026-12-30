/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::KeyboardBinding::KeyboardLayoutMapMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::maplike;
use dom_struct::dom_struct;
use indexmap::IndexMap;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::like::Maplike;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct KeyboardLayoutMap {
    reflector: Reflector,
    #[custom_trace]
    labels: DomRefCell<IndexMap<DOMString, DOMString>>,
}

impl Maplike for KeyboardLayoutMap {
    type Key = DOMString;
    type Value = DOMString;
    maplike!(self, labels);
}

impl KeyboardLayoutMap {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        labels: Vec<(String, String)>,
    ) -> DomRoot<Self> {
        let labels = labels
            .into_iter()
            .map(|(code, label)| (DOMString::from(code), DOMString::from(label)))
            .collect();
        reflect_dom_object(
            cx,
            Box::new(KeyboardLayoutMap {
                reflector: Reflector::new(),
                labels: DomRefCell::new(labels),
            }),
            global,
        )
    }
}

impl KeyboardLayoutMapMethods<crate::DomTypeHolder> for KeyboardLayoutMap {
    fn Size(&self) -> u32 {
        self.labels.borrow().len() as u32
    }
}
