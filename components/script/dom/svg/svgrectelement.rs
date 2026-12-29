/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;

use crate::dom::bindings::codegen::Bindings::SVGRectElementBinding::SVGRectElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svganimatedlength::SVGAnimatedLength;
use crate::dom::svg::svggeometryelement::SVGGeometryElement;

#[dom_struct]
pub(crate) struct SVGRectElement {
    svggeometryelement: SVGGeometryElement,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    rx: MutNullableDom<SVGAnimatedLength>,
    ry: MutNullableDom<SVGAnimatedLength>,
}

impl SVGRectElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGRectElement {
        SVGRectElement {
            x: Default::default(),
            y: Default::default(),
            width: Default::default(),
            height: Default::default(),
            rx: Default::default(),
            ry: Default::default(),
            svggeometryelement: SVGGeometryElement::new_inherited(local_name, prefix, document),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGRectElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGRectElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }
}

impl VirtualMethods for SVGRectElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGeometryElement>() as &dyn VirtualMethods)
    }
}

impl SVGRectElementMethods<crate::DomTypeHolder> for SVGRectElement {
    fn X(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.x
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("x")))
    }
    fn Y(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.y
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("y")))
    }
    fn Width(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.width.or_init(|| {
            SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("width"))
        })
    }
    fn Height(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.height.or_init(|| {
            SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("height"))
        })
    }
    fn Rx(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.rx
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("rx")))
    }
    fn Ry(&self, cx: &mut js::context::JSContext) -> DomRoot<SVGAnimatedLength> {
        self.ry
            .or_init(|| SVGAnimatedLength::new(cx, self.upcast::<Element>(), LocalName::from("ry")))
    }
}
