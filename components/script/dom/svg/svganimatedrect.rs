/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGAnimatedRectBinding::SVGAnimatedRectMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::element::Element;
use crate::dom::svg::svgrect::SVGRect;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct SVGAnimatedRect {
    reflector_: Reflector,
    element: Dom<Element>,
    base: MutNullableDom<SVGRect>,
    animated: MutNullableDom<SVGRect>,
}

impl SVGAnimatedRect {
    pub(crate) fn new(cx: &mut JSContext, element: &Element) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                base: Default::default(),
                animated: Default::default(),
            }),
            &*element.global(),
        )
    }
}

impl SVGAnimatedRectMethods<crate::DomTypeHolder> for SVGAnimatedRect {
    fn BaseVal(&self, cx: &mut JSContext) -> DomRoot<SVGRect> {
        self.base
            .or_init(|| SVGRect::for_view_box(cx, &self.element, false))
    }

    fn AnimVal(&self, cx: &mut JSContext) -> DomRoot<SVGRect> {
        self.animated
            .or_init(|| SVGRect::for_view_box(cx, &self.element, true))
    }
}
