/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::abstractrange::bp_position;
use crate::dom::bindings::codegen::Bindings::HighlightBinding::HighlightMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::types::{Document, HTMLImageElement, Text};
use js::context::NoGC;
use rustc_hash::FxHashMap;
use style::dom::OpaqueNode;

use crate::dom::bindings::codegen::Bindings::HighlightRegistryBinding::{
    HighlightHitResult, HighlightRegistryMethods, HighlightsFromPointOptions,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::dom::highlight::{Highlight, InsertionOrder};
use dom_struct::dom_struct;
use indexmap::IndexMap;
use js::context::JSContext;
use layout_api::HitTestFlags;
use script_bindings::cell::DomRefCell;
use script_bindings::like::Maplike;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::trace::RootedTraceableBox;

#[dom_struct]
pub(crate) struct HighlightRegistry {
    reflector: Reflector,
    order: DomRefCell<InsertionOrder>,
    #[custom_trace]
    entries: DomRefCell<IndexMap<DOMString, Dom<Highlight>>>,
}
impl HighlightRegistry {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                order: DomRefCell::new(InsertionOrder::default()),
                entries: DomRefCell::new(IndexMap::new()),
            }),
            global,
        )
    }
    fn invalidate(&self, _: &mut JSContext) {
        self.global()
            .as_window()
            .Document()
            .add_rendering_update_reason(
                crate::dom::document::RenderingUpdateReason::HighlightsChanged,
            );
    }
}
impl HighlightRegistryMethods<crate::DomTypeHolder> for HighlightRegistry {
    /// <https://drafts.csswg.org/css-highlight-api-1/#interactions>
    fn HighlightsFromPoint(
        &self,
        cx: &mut JSContext,
        x: Finite<f32>,
        y: Finite<f32>,
        options: &HighlightsFromPointOptions,
    ) -> Vec<RootedTraceableBox<HighlightHitResult>> {
        let global = self.global();
        let window = global.as_window();
        let viewport = window.viewport_details().size;
        if !window.Document().has_browsing_context()
            || *x < 0.0
            || *y < 0.0
            || *x >= viewport.width
            || *y >= viewport.height
        {
            return vec![];
        }
        let point = euclid::Point2D::new(*x, *y);
        let Some(hit) =
            window.hit_test_from_point_in_viewport(cx, HitTestFlags::IncludeDomPosition, point)
        else {
            return vec![];
        };
        let node = hit
            .dom_position_for_selection
            .map_or(hit.node, |boundary| boundary.container);
        if !node.is::<Text>() && !node.is::<HTMLImageElement>() {
            return vec![];
        }
        if let Some(root) = node.containing_shadow_root()
            && !options.shadowRoots.iter().any(|allowed| **allowed == *root)
        {
            return vec![];
        }

        // Snapshot before querying layout. Equal priorities use reverse registration order.
        let mut layers: Vec<_> = self
            .entries
            .borrow()
            .values()
            .map(|h| DomRoot::from_ref(&**h))
            .collect();
        layers.sort_by_key(|highlight| highlight.Priority());
        let mut results = Vec::new();
        for highlight in layers.into_iter().rev() {
            let candidates: Vec<_> = highlight
                .ranges()
                .iter()
                .map(|r| DomRoot::from_ref(&**r))
                .collect();
            let mut ranges = Vec::new();
            for range in candidates {
                let start = range.start().node().get();
                let end = range.end().node().get();
                let from = range.start().offset().0;
                let to = range.end().offset().0;
                let no_gc = cx.no_gc();
                if from > start.len()
                    || to > end.len()
                    || start.root_node_unrooted(no_gc) != node.root_node_unrooted(no_gc)
                    || end.root_node_unrooted(no_gc) != node.root_node_unrooted(no_gc)
                    || !bp_position(no_gc, &start, from, &end, to).is_lt()
                    || !bp_position(no_gc, &start, from, &node, node.len()).is_lt()
                    || !bp_position(no_gc, &node, 0, &end, to).is_lt()
                {
                    continue;
                }
                if range.client_rects_for_node(cx, &node).iter().any(|rect| {
                    *x >= rect.min_x().to_f32_px()
                        && *x < rect.max_x().to_f32_px()
                        && *y >= rect.min_y().to_f32_px()
                        && *y < rect.max_y().to_f32_px()
                }) {
                    ranges.push(range);
                }
            }
            if !ranges.is_empty() {
                results.push(RootedTraceableBox::new(HighlightHitResult {
                    highlight: Dom::from_ref(&*highlight),
                    ranges: ranges.iter().map(|range| Dom::from_ref(&**range)).collect(),
                }));
            }
        }
        results
    }

    fn Size(&self) -> u32 {
        self.entries.borrow().len() as u32
    }
}
impl Maplike for HighlightRegistry {
    type Key = DOMString;
    type Value = DomRoot<Highlight>;
    fn next_live_entry(&self, _: &mut JSContext, cursor: u64) -> Option<(u32, u64)> {
        self.order.borrow().next_entry(cursor)
    }
    fn get_index(&self, _: &mut JSContext, index: u32) -> Option<(Self::Key, Self::Value)> {
        self.entries
            .borrow()
            .get_index(index as usize)
            .map(|(name, h)| (name.clone(), DomRoot::from_ref(&**h)))
    }
    fn size(&self, _: &mut JSContext) -> u32 {
        self.Size()
    }
    fn get(&self, _: &mut JSContext, key: Self::Key) -> Option<Self::Value> {
        self.entries
            .borrow()
            .get(&key)
            .map(|h| DomRoot::from_ref(&**h))
    }
    fn has(&self, _: &mut JSContext, key: Self::Key) -> bool {
        self.entries.borrow().contains_key(&key)
    }
    fn set(&self, cx: &mut JSContext, key: Self::Key, value: Self::Value) {
        if self
            .entries
            .borrow_mut()
            .insert(key, Dom::from_ref(&*value))
            .is_none()
        {
            self.order.borrow_mut().append();
        }
        self.invalidate(cx);
    }
    fn clear(&self, cx: &mut JSContext) {
        self.entries.borrow_mut().clear();
        self.order.borrow_mut().ids.clear();
        self.invalidate(cx);
    }
    fn delete(&self, cx: &mut JSContext, key: Self::Key) -> bool {
        let removed = self.entries.borrow_mut().shift_remove_full(&key);
        if let Some((index, _, _)) = removed {
            self.order.borrow_mut().ids.remove(index);
            self.invalidate(cx);
        }
        removed.is_some()
    }
}

// A layout snapshot contains only owned names and UTF-16 offsets. Never
// traverse live range boundary points on a parallel layout thread.
pub(crate) type HighlightSpans = FxHashMap<OpaqueNode, Vec<(String, u32, u32)>>;

impl HighlightRegistry {
    pub(crate) fn contains_ranges(&self) -> bool {
        !self.entries.borrow().is_empty()
    }

    pub(crate) fn spans(&self, no_gc: &NoGC, document: &Document) -> HighlightSpans {
        let entries = self.entries.borrow();
        let mut layers: Vec<_> = entries.iter().collect();
        layers.sort_by_key(|(_, highlight)| highlight.Priority());
        let mut spans = HighlightSpans::default();
        for (name, highlight) in layers {
            let mut coverage: FxHashMap<OpaqueNode, Vec<(u32, u32)>> = FxHashMap::default();
            for range in highlight.ranges().iter() {
                let start = range.start().node().get();
                let end = range.end().node().get();
                let from = range.start().offset().0;
                let to = range.end().offset().0;
                if !start.is_connected()
                    || !end.is_connected()
                    || &*start.owner_doc() != document
                    || from > start.len()
                    || to > end.len()
                {
                    continue;
                }
                let Some(ancestor) = start.common_ancestor(&end, ShadowIncluding::No) else {
                    continue;
                };
                if !bp_position(no_gc, &start, from, &end, to).is_lt() {
                    continue;
                }
                for node in ancestor.traverse_preorder_unrooted(no_gc, ShadowIncluding::No) {
                    // A replaced image occupies one child slot in its parent,
                    // with no character offsets inside the image itself.
                    if node.is::<HTMLImageElement>() {
                        if bp_position(no_gc, &start, from, &node, 0).is_lt()
                            && bp_position(no_gc, &node, 0, &end, to).is_lt()
                        {
                            coverage.entry(node.to_opaque()).or_default().push((0, 1));
                        }
                        continue;
                    }
                    if !node.is::<Text>() || node.len() == 0 {
                        continue;
                    }
                    if !bp_position(no_gc, &node, 0, &end, to).is_lt() {
                        break;
                    }
                    if !bp_position(no_gc, &start, from, &node, node.len()).is_lt() {
                        continue;
                    }
                    let left = if **node == *start { from } else { 0 };
                    let right = if **node == *end { to } else { node.len() };
                    if left < right {
                        coverage
                            .entry(node.to_opaque())
                            .or_default()
                            .push((left, right));
                    }
                }
            }
            // One overlay per name. Overlapping ranges in the same layer
            // must not darken a translucent background multiple times.
            for (key, mut intervals) in coverage {
                intervals.sort_unstable();
                let output = spans.entry(key).or_default();
                for (start, end) in intervals {
                    if let Some((last_name, _, last_end)) = output.last_mut()
                        && name.str() == last_name.as_str()
                        && start <= *last_end
                    {
                        *last_end = (*last_end).max(end);
                    } else {
                        output.push((name.to_string(), start, end));
                    }
                }
            }
        }
        spans
    }
}
