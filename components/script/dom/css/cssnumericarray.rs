/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSNumericArrayBinding::CSSNumericArrayMethods;
use crate::dom::types::{CSSNumericValue, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::{Dom, DomRoot};

#[dom_struct]
pub(crate) struct CSSNumericArray {
    reflector: Reflector,
    entries: Vec<Dom<CSSNumericValue>>,
}

impl CSSNumericArray {
    pub(super) fn new(
        cx: &mut JSContext,
        window: &Window,
        values: &[DomRoot<CSSNumericValue>],
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                entries: values.iter().map(|value| Dom::from_ref(&**value)).collect(),
            }),
            window,
        )
    }

    pub(super) fn entries(&self) -> &[Dom<CSSNumericValue>] {
        &self.entries
    }
}

impl CSSNumericArrayMethods<crate::DomTypeHolder> for CSSNumericArray {
    fn Length(&self) -> u32 {
        self.entries.len() as u32
    }
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<CSSNumericValue>> {
        self.entries
            .get(index as usize)
            .map(|value| value.as_rooted())
    }
}
