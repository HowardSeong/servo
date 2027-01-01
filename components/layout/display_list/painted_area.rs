/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Leaving out the contents of long documents that are far from the viewport.

use servo_base::id::ScrollTreeNodeId;
use webrender_api::units::{LayoutRect, LayoutSize, LayoutVector2D};

/// How far from the viewport the contents of a document are painted, as in other browsers.
const PAINTED_DISTANCE: f32 = 4000.0;

/// How close to the edge of the painted area the viewport can be before painting again.
const REPAINT_DISTANCE: f32 = 2000.0;

/// How far shadows, wide glyphs and the like can be from the box they belong to when it is left
/// out. This has to be smaller than [`REPAINT_DISTANCE`].
pub(crate) const MAXIMUM_OVERFLOW: f32 = 1000.0;

/// The part of a document that is in its display list. Only the contents that directly scroll
/// with the viewport are left out: anything in other scroll frames, transforms and filters may be
/// visible somewhere else.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PaintedArea {
    rect: LayoutRect,
    scroll_node: ScrollTreeNodeId,
    /// The number of open stacking contexts that may move their contents.
    unbounded_stacking_contexts: usize,
    left_out_contents: bool,
}

impl PaintedArea {
    pub(crate) fn new(
        viewport: LayoutSize,
        offset: LayoutVector2D,
        scroll_node: ScrollTreeNodeId,
    ) -> Self {
        Self {
            rect: visible_rect(viewport, offset).inflate(PAINTED_DISTANCE, PAINTED_DISTANCE),
            scroll_node,
            unbounded_stacking_contexts: 0,
            left_out_contents: false,
        }
    }

    pub(crate) fn enter_unbounded_stacking_context(&mut self) {
        self.unbounded_stacking_contexts += 1;
    }

    pub(crate) fn leave_unbounded_stacking_context(&mut self) {
        self.unbounded_stacking_contexts -= 1;
    }

    /// Whether `rect`, in the coordinates of `scroll_node`, is outside of the painted area.
    pub(crate) fn is_far(&self, rect: LayoutRect, scroll_node: ScrollTreeNodeId) -> bool {
        (rect.max.x < self.rect.min.x ||
            rect.max.y < self.rect.min.y ||
            rect.min.x > self.rect.max.x ||
            rect.min.y > self.rect.max.y) &&
            scroll_node == self.scroll_node &&
            self.unbounded_stacking_contexts == 0
    }

    /// Whether to leave out something at `rect`, in the coordinates of `scroll_node`, that reaches
    /// up to `overflow` beyond it.
    pub(crate) fn leaves_out(
        &mut self,
        rect: LayoutRect,
        scroll_node: ScrollTreeNodeId,
        overflow: f32,
    ) -> bool {
        if !self.is_far(rect, scroll_node) || overflow > MAXIMUM_OVERFLOW {
            return false;
        }
        self.left_out_contents = true;
        true
    }

    /// Whether there may be contents to paint near the viewport once it is at `offset`.
    pub(crate) fn needs_repaint(&self, viewport: LayoutSize, offset: LayoutVector2D) -> bool {
        self.left_out_contents &&
            !self.rect.contains_box(
                &visible_rect(viewport, offset).inflate(REPAINT_DISTANCE, REPAINT_DISTANCE),
            )
    }

    /// Whether the viewport shows contents that may have been left out at `offset`.
    pub(crate) fn is_outside(&self, viewport: LayoutSize, offset: LayoutVector2D) -> bool {
        self.left_out_contents &&
            !self.rect.contains_box(
                &visible_rect(viewport, offset).inflate(MAXIMUM_OVERFLOW, MAXIMUM_OVERFLOW),
            )
    }
}

fn visible_rect(viewport: LayoutSize, offset: LayoutVector2D) -> LayoutRect {
    LayoutRect::from_origin_and_size(offset.to_point(), viewport)
}

#[cfg(test)]
mod tests {
    use webrender_api::units::{LayoutPoint, LayoutRect, LayoutSize, LayoutVector2D};

    use super::PaintedArea;

    const VIEWPORT: LayoutSize = LayoutSize::new(1000.0, 800.0);

    fn box_at(y: f32) -> LayoutRect {
        LayoutRect::from_origin_and_size(LayoutPoint::new(0.0, y), LayoutSize::new(100.0, 20.0))
    }

    fn offset(y: f32) -> LayoutVector2D {
        LayoutVector2D::new(0.0, y)
    }

    #[test]
    fn only_far_contents_are_left_out() {
        let node = Default::default();
        let mut area = PaintedArea::new(VIEWPORT, offset(10_000.0), node);
        for (y, left_out) in [(5000.0, true), (6000.0, false), (14_800.0, false), (15_000.0, true)]
        {
            assert_eq!(area.leaves_out(box_at(y), node, 0.0), left_out, "{y}");
        }
        assert!(!area.leaves_out(box_at(0.0), node, 5000.0));
        assert!(!area.leaves_out(box_at(f32::NAN), node, 0.0));
        area.enter_unbounded_stacking_context();
        assert!(!area.leaves_out(box_at(0.0), node, 0.0));
        area.leave_unbounded_stacking_context();
        assert!(area.leaves_out(box_at(0.0), node, 0.0));
    }

    #[test]
    fn repaints_before_the_edge_is_visible() {
        let node = Default::default();
        let mut area = PaintedArea::new(VIEWPORT, offset(0.0), node);
        // Everything has been painted so far.
        assert!(!area.needs_repaint(VIEWPORT, offset(9000.0)));
        assert!(area.leaves_out(box_at(9000.0), node, 0.0));
        assert!(!area.needs_repaint(VIEWPORT, offset(1900.0)));
        assert!(area.needs_repaint(VIEWPORT, offset(2100.0)));
        assert!(!area.is_outside(VIEWPORT, offset(2100.0)));
        assert!(area.is_outside(VIEWPORT, offset(3100.0)));
    }
}
