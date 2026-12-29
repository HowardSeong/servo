/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGAnimatedLengthBinding::SVGAnimatedLengthMethods;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::svg::svglength::SVGLength;
use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use crate::dom::bindings::reflector::DomGlobal;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct SVGAnimatedLength {
    reflector_: Reflector,
    element: Dom<Element>,
    #[no_trace]
    name: LocalName,
    base: MutNullableDom<SVGLength>,
    animated: MutNullableDom<SVGLength>,
}

impl SVGAnimatedLength {
    pub(crate) fn new(cx: &mut JSContext, element: &Element, name: LocalName) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                base: Default::default(),
                animated: Default::default(),
            }),
            &*element.global(),
        )
    }
}

impl SVGAnimatedLengthMethods<crate::DomTypeHolder> for SVGAnimatedLength {
    fn BaseVal(&self, cx: &mut JSContext) -> DomRoot<SVGLength> {
        self.base
            .or_init(|| SVGLength::new(cx, &self.element, self.name.clone(), false))
    }

    fn AnimVal(&self, cx: &mut JSContext) -> DomRoot<SVGLength> {
        self.animated
            .or_init(|| SVGLength::new(cx, &self.element, self.name.clone(), true))
    }
}
