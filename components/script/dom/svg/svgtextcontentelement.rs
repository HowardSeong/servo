/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use stylo_dom::ElementState;

use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;

use crate::dom::bindings::codegen::Bindings::DOMPointBinding::DOMPointInit;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::SVGTextContentElementBinding::SVGTextContentElementMethods;
use crate::dom::bindings::codegen::Bindings::SelectionBinding::SelectionMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::document::Document;
use crate::dom::dompoint::DOMPoint;
use crate::dom::domrect::DOMRect;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{Node, NodeTraits};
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

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__selectSubString>
    fn SelectSubString(&self, cx: &mut JSContext, charnum: u32, nchars: u32) -> Fallible<()> {
        let node = self.upcast::<Node>();
        let count = self.GetNumberOfChars(cx) as u32;
        if charnum >= count {
            return Err(Error::IndexSize(None));
        }
        let Some(viewport) = node.outer_svg_viewport() else {
            return Ok(());
        };
        let Some((anchor, start)) = viewport.text_source_position(node, charnum) else {
            return Ok(());
        };
        let end = charnum.saturating_add(nchars).min(count);
        let (focus, finish) = if end == charnum {
            (anchor.clone(), start)
        } else {
            let Some((focus, last)) = viewport.text_source_position(node, end - 1) else {
                return Ok(());
            };
            (focus, last + 1)
        };
        if let Some(selection) = node.owner_doc().GetSelection(cx) {
            selection.SetBaseAndExtent(cx, &anchor, start, &focus, finish)?;
        }
        Ok(())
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

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getStartPositionOfChar>
    fn GetStartPositionOfChar(
        &self,
        cx: &mut JSContext,
        index: u32,
    ) -> Fallible<DomRoot<DOMPoint>> {
        self.position(cx, index, false)
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getEndPositionOfChar>
    fn GetEndPositionOfChar(&self, cx: &mut JSContext, index: u32) -> Fallible<DomRoot<DOMPoint>> {
        self.position(cx, index, true)
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getExtentOfChar>
    fn GetExtentOfChar(&self, cx: &mut JSContext, index: u32) -> Fallible<DomRoot<DOMRect>> {
        let [x, y, width, height] = self
            .cell(cx, index)?
            .map(GlyphCell::extent)
            .unwrap_or_default();
        Ok(DOMRect::new(
            cx,
            self.owner_window().upcast(),
            x,
            y,
            width,
            height,
        ))
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getRotationOfChar>
    fn GetRotationOfChar(&self, cx: &mut JSContext, index: u32) -> Fallible<Finite<f32>> {
        let angle = self
            .cell(cx, index)?
            .map(|cell| cell.rotation)
            .unwrap_or(0.0);
        Ok(Finite::wrap(angle))
    }

    /// <https://svgwg.org/svg2-draft/text.html#__svg__SVGTextContentElement__getCharNumAtPosition>
    fn GetCharNumAtPosition(&self, cx: &mut JSContext, point: &DOMPointInit) -> i32 {
        self.measure(cx, |units| {
            units.iter().position(|unit| {
                unit.cell
                    .is_some_and(|cell| cell.contains(point.x, point.y))
            })
        })
        .flatten()
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or(-1)
    }
}

impl SVGTextContentElement {
    fn cell(&self, cx: &mut JSContext, index: u32) -> Fallible<Option<GlyphCell>> {
        self.measure(cx, |units| units.get(index as usize).map(|unit| unit.cell))
            .flatten()
            .ok_or(Error::IndexSize(None))
    }

    fn position(&self, cx: &mut JSContext, index: u32, end: bool) -> Fallible<DomRoot<DOMPoint>> {
        let [x, y] = self
            .cell(cx, index)?
            .map(|cell| {
                let offset = if end != cell.rtl { cell.advance } else { 0.0 };
                let [x, y] = cell.point(offset, 0.0);
                let [dx, dy] = cell.baseline_offset.map(f64::from);
                [x - dx, y - dy]
            })
            .unwrap_or_default();
        Ok(DOMPoint::new(
            cx,
            self.owner_window().upcast(),
            x,
            y,
            0.0,
            1.0,
        ))
    }

    fn measure<T>(&self, cx: &mut JSContext, measure: impl FnOnce(&[TextUnit]) -> T) -> Option<T> {
        let node = self.upcast::<Node>();
        if !node.is_connected() {
            return None;
        }
        node.outer_svg_viewport()?
            .with_text_units(cx, node, measure)
    }

    fn length(advances: &[TextUnit]) -> Finite<f32> {
        // Iterator::sum starts at -0.0, observable for an empty substring in JS.
        let length = advances
            .iter()
            .fold(0.0, |total, unit| total + f64::from(unit.advance));
        Finite::wrap(length.min(f64::from(f32::MAX)) as f32)
    }
}

#[derive(MallocSizeOf)]
pub(crate) struct TextUnit {
    pub(crate) painted: bool,
    pub(crate) visible: bool,
    pub(crate) code_unit: u16,
    pub(crate) advance: f32,
    pub(crate) cell: Option<GlyphCell>,
}

#[derive(Clone, Copy, MallocSizeOf)]
pub(crate) struct GlyphCell {
    transform: [f32; 6],
    ascent: f32,
    descent: f32,
    advance: f32,
    rtl: bool,
    rotation: f32,
    baseline_offset: [f32; 2],
}

impl GlyphCell {
    pub(crate) fn from_layout(cell: &resvg::usvg::layout::GlyphCell) -> Self {
        let t = cell.transform;
        Self {
            transform: [t.sx, t.ky, t.kx, t.sy, t.tx, t.ty],
            ascent: cell.ascent,
            descent: cell.descent,
            advance: cell.advance,
            rtl: cell.rtl,
            rotation: cell.rotation,
            baseline_offset: cell.baseline_offset,
        }
    }

    fn point(self, x: f32, y: f32) -> [f64; 2] {
        let [a, b, c, d, e, f] = self.transform.map(f64::from);
        [
            a * f64::from(x) + c * f64::from(y) + e,
            b * f64::from(x) + d * f64::from(y) + f,
        ]
    }

    pub(crate) fn corners(self, caret_end: Option<bool>) -> [[f64; 2]; 4] {
        let (start, end) = match caret_end {
            Some(end) if end != self.rtl => (self.advance, self.advance),
            Some(_) => (0.0, 0.0),
            None => (0.0, self.advance),
        };
        [
            self.point(start, -self.ascent),
            self.point(end, -self.ascent),
            self.point(start, -self.descent),
            self.point(end, -self.descent),
        ]
    }

    fn extent(self) -> [f64; 4] {
        let mut left = f64::INFINITY;
        let mut top = f64::INFINITY;
        let mut right = f64::NEG_INFINITY;
        let mut bottom = f64::NEG_INFINITY;
        for [x, y] in self.corners(None) {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        [left, top, right - left, bottom - top]
    }

    fn contains(self, x: f64, y: f64) -> bool {
        self.caret_end(x, y).is_some()
    }

    pub(crate) fn caret_end(self, x: f64, y: f64) -> Option<bool> {
        // Test in glyph space so rotated cells do not accept points in
        // the empty corners of their axis-aligned extents.
        let [a, b, c, d, e, f] = self.transform.map(f64::from);
        let determinant = a * d - b * c;
        if determinant == 0.0 {
            return None;
        }
        let local_x = (d * (x - e) - c * (y - f)) / determinant;
        let local_y = (a * (y - f) - b * (x - e)) / determinant;
        ((0.0..f64::from(self.advance)).contains(&local_x)
            && (-f64::from(self.ascent)..-f64::from(self.descent)).contains(&local_y))
        .then_some((local_x >= f64::from(self.advance) * 0.5) != self.rtl)
    }
}
