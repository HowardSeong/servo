/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGGraphicsElementBinding::{
    SVGBoundingBoxOptions, SVGGraphicsElementMethods,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::document::Document;
use crate::dom::dommatrix::DOMMatrix;
use crate::dom::domrect::DOMRect;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svgsvgelement::SVGSVGElement;

#[dom_struct]
pub(crate) struct SVGGraphicsElement {
    svgelement: SVGElement,
}

impl SVGGraphicsElement {
    fn coordinate_matrix(
        &self,
        cx: &mut js::context::JSContext,
        screen: bool,
    ) -> Option<DomRoot<DOMMatrix>> {
        let node = self.upcast::<Node>();
        let outer = node.outer_svg_viewport();
        let viewport = outer
            .as_deref()
            .or_else(|| self.downcast::<SVGSVGElement>())?;
        let matrix = viewport.graphics_transform(cx, node, screen)?;
        Some(DOMMatrix::new(
            cx,
            self.owner_window().upcast(),
            matrix.is_2d(),
            matrix,
        ))
    }

    pub(crate) fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGGraphicsElement {
        SVGGraphicsElement::new_inherited_with_state(
            ElementState::empty(),
            tag_name,
            prefix,
            document,
        )
    }

    pub(crate) fn new_inherited_with_state(
        state: ElementState,
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGGraphicsElement {
        SVGGraphicsElement {
            svgelement: SVGElement::new_inherited_with_state(state, tag_name, prefix, document),
        }
    }
}

impl VirtualMethods for SVGGraphicsElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}

impl SVGGraphicsElementMethods<crate::DomTypeHolder> for SVGGraphicsElement {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__getCTM>
    fn GetCTM(&self, cx: &mut js::context::JSContext) -> Option<DomRoot<DOMMatrix>> {
        self.coordinate_matrix(cx, false)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__getScreenCTM>
    fn GetScreenCTM(&self, cx: &mut js::context::JSContext) -> Option<DomRoot<DOMMatrix>> {
        self.coordinate_matrix(cx, true)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__getBBox>
    fn GetBBox(
        &self,
        cx: &mut js::context::JSContext,
        options: &SVGBoundingBoxOptions,
    ) -> DomRoot<DOMRect> {
        let node = self.upcast::<Node>();
        let outer = node.outer_svg_viewport();
        let viewport = outer
            .as_deref()
            .or_else(|| self.downcast::<SVGSVGElement>());
        // The object bounds exclude the element's own transform and any
        // viewport scroll. Marker and clipping options need separate geometry.
        let bounds = if options.fill || options.stroke {
            viewport.and_then(|svg| svg.graphics_user_bounds(cx, node, options.stroke))
        } else {
            None
        };
        let [x, y, width, height] = bounds.unwrap_or_default();
        DOMRect::new(
            cx,
            self.owner_window().upcast(),
            x.into(),
            y.into(),
            width.into(),
            height.into(),
        )
    }
}
