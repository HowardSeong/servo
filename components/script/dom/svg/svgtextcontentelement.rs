/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use stylo_dom::ElementState;

use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;

use crate::dom::bindings::codegen::Bindings::SVGTextContentElementBinding::SVGTextContentElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;

#[dom_struct]
pub(crate) struct SVGTextContentElement {
    svggraphicselement: SVGGraphicsElement,
}

impl SVGTextContentElement {
    pub(crate) fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGTextContentElement {
        SVGTextContentElement::new_inherited_with_state(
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
    ) -> SVGTextContentElement {
        SVGTextContentElement {
            svggraphicselement: SVGGraphicsElement::new_inherited_with_state(
                state, tag_name, prefix, document,
            ),
        }
    }
}

impl VirtualMethods for SVGTextContentElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }
}

impl SVGTextContentElementMethods<crate::DomTypeHolder> for SVGTextContentElement {
    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getNumberOfChars>
    fn GetNumberOfChars(&self, cx: &mut JSContext) -> i32 {
        self.measure(cx, |advances| advances.len().min(i32::MAX as usize) as i32)
            .unwrap_or(0)
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getComputedTextLength>
    fn GetComputedTextLength(&self, cx: &mut JSContext) -> Finite<f32> {
        self.measure(cx, Self::length).unwrap_or(Finite::wrap(0.0))
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getSubStringLength>
    fn GetSubStringLength(
        &self,
        cx: &mut JSContext,
        start: u32,
        count: u32,
    ) -> Fallible<Finite<f32>> {
        self.measure(cx, |advances| {
            let start = start as usize;
            if start >= advances.len() {
                return Err(Error::IndexSize(None));
            }
            let end = start.saturating_add(count as usize).min(advances.len());
            Ok(Self::length(&advances[start..end]))
        })
        .unwrap_or(Err(Error::IndexSize(None)))
    }
}

impl SVGTextContentElement {
    fn measure<T>(&self, cx: &mut JSContext, measure: impl FnOnce(&[f32]) -> T) -> Option<T> {
        let node = self.upcast::<Node>();
        if !node.is_connected() {
            return None;
        }
        node.outer_svg_viewport()?
            .with_text_advances(cx, node, measure)
    }

    fn length(advances: &[f32]) -> Finite<f32> {
        // Iterator::sum starts at -0.0, observable for an empty substring in JS.
        let length = advances
            .iter()
            .fold(0.0, |total, &value| total + f64::from(value));
        Finite::wrap(length.min(f64::from(f32::MAX)) as f32)
    }
}
