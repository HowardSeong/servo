/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::SVGCircleElementBinding::SVGCircleElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedlength::SVGAnimatedLength;
use crate::dom::svg::svggeometryelement::SVGGeometryElement;

#[dom_struct]
pub(crate) struct SVGCircleElement {
    svggeometryelement: SVGGeometryElement,
    cx: MutNullableDom<SVGAnimatedLength>,
    cy: MutNullableDom<SVGAnimatedLength>,
    r: MutNullableDom<SVGAnimatedLength>,
}

impl SVGCircleElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGCircleElement {
        SVGCircleElement {
            cx: Default::default(),
            cy: Default::default(),
            r: Default::default(),
            svggeometryelement: SVGGeometryElement::new_inherited(local_name, prefix, document),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGCircleElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGCircleElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl VirtualMethods for SVGCircleElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGeometryElement>() as &dyn VirtualMethods)
    }
}

impl SVGCircleElementMethods<crate::DomTypeHolder> for SVGCircleElement {
    fn Cx(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.cx
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("cx")))
    }

    fn Cy(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.cy
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("cy")))
    }

    fn R(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.r
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("r")))
    }
}
