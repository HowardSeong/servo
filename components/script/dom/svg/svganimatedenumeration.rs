/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGAnimatedEnumerationBinding::SVGAnimatedEnumerationMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct SVGAnimatedEnumeration {
    reflector_: Reflector,
    element: Dom<Element>,
    #[no_trace]
    name: LocalName,
}
impl SVGAnimatedEnumeration {
    pub(crate) fn new(cx: &mut JSContext, element: &Element, name: &str) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name: LocalName::from(name),
            }),
            &*element.global(),
        )
    }
}
impl SVGAnimatedEnumerationMethods<crate::DomTypeHolder> for SVGAnimatedEnumeration {
    fn BaseVal(&self) -> u16 {
        let value = self.element.get_string_attribute(&self.name);
        match (&*self.name, &*value.str()) {
            ("orient", "auto") | ("markerUnits", "userSpaceOnUse") => 1,
            ("orient", "auto-start-reverse") => 3,
            _ => 2,
        }
    }
    fn AnimVal(&self) -> u16 {
        self.BaseVal()
    }
    fn SetBaseVal(&self, cx: &mut JSContext, value: u16) -> Fallible<()> {
        let text = match (&*self.name, value) {
            ("markerUnits", 1) => "userSpaceOnUse",
            ("markerUnits", 2) => "strokeWidth",
            ("orient", 1) => "auto",
            ("orient", 2) => {
                if self.BaseVal() == 2 && self.element.has_attribute(&self.name) {
                    return Ok(());
                }
                "0"
            },
            ("orient", 3) => "auto-start-reverse",
            _ => return Err(Error::Type(c"Invalid SVG enumeration value".to_owned())),
        };
        self.element
            .set_string_attribute(cx, &self.name, text.into());
        Ok(())
    }
}
