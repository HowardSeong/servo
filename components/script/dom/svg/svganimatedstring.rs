/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::SVGAnimatedStringBinding::SVGAnimatedStringMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::Dom;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct SVGAnimatedString {
    reflector_: Reflector,
    owner: Dom<Element>,
}

impl SVGAnimatedString {
    pub(crate) fn for_class(cx: &mut JSContext, owner: &Element) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                owner: Dom::from_ref(owner),
            }),
            &*owner.global(),
        )
    }
}

impl SVGAnimatedStringMethods<crate::DomTypeHolder> for SVGAnimatedString {
    fn BaseVal(&self) -> DOMString {
        self.owner.ClassName()
    }

    fn SetBaseVal(&self, cx: &mut JSContext, value: DOMString) {
        self.owner.SetClassName(cx, value);
    }

    fn AnimVal(&self) -> DOMString {
        self.BaseVal()
    }
}
