/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGAngleBinding::SVGAngleMethods;
use crate::dom::bindings::codegen::Bindings::SVGMarkerElementBinding::SVGMarkerElementMethods;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::element::Element;
use crate::dom::svg::svgangle::SVGAngle;
use crate::dom::svg::svganimatedangle::SVGAnimatedAngle;
use crate::dom::svg::svganimatedenumeration::SVGAnimatedEnumeration;
use js::context::JSContext;
use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::rust::HandleObject;
use stylo_dom::ElementState;

use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svgelement::SVGElement;

#[dom_struct]
pub(crate) struct SVGMarkerElement {
    svgelement: SVGElement,
    marker_units: MutNullableDom<SVGAnimatedEnumeration>,
    orient_type: MutNullableDom<SVGAnimatedEnumeration>,
    orient_angle: MutNullableDom<SVGAnimatedAngle>,
}

impl SVGMarkerElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGMarkerElement {
        SVGMarkerElement {
            marker_units: Default::default(),
            orient_type: Default::default(),
            orient_angle: Default::default(),
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGMarkerElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGMarkerElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl VirtualMethods for SVGMarkerElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}

impl SVGMarkerElementMethods<crate::DomTypeHolder> for SVGMarkerElement {
    fn OrientType(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedEnumeration> {
        self.orient_type
            .or_init(|| SVGAnimatedEnumeration::new(cx, self.upcast(), "orient"))
    }
    fn MarkerUnits(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedEnumeration> {
        self.marker_units
            .or_init(|| SVGAnimatedEnumeration::new(cx, self.upcast(), "markerUnits"))
    }
    fn SetOrientToAuto(&self, cx: &mut JSContext) {
        self.upcast::<Element>().set_string_attribute(
            cx,
            &LocalName::from("orient"),
            "auto".into(),
        );
    }
    fn SetOrientToAngle(&self, cx: &mut JSContext, angle: &SVGAngle) {
        self.upcast::<Element>().set_string_attribute(
            cx,
            &LocalName::from("orient"),
            angle.ValueAsString(),
        );
    }
    fn OrientAngle(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedAngle> {
        self.orient_angle
            .or_init(|| SVGAnimatedAngle::new(cx, self.upcast()))
    }
}
