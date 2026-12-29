/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::LockManagerBinding::{LockMethods, LockMode};
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct Lock {
    reflector_: Reflector,
    name: TracedDOMString,
    mode: LockMode,
}

impl Lock {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        name: DOMString,
        mode: LockMode,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                name: name.traced(),
                mode,
            }),
            global,
        )
    }
}

impl LockMethods<crate::DomTypeHolder> for Lock {
    fn Name(&self) -> DOMString {
        self.name.clone().root()
    }
    fn Mode(&self) -> LockMode {
        self.mode
    }
}
