/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::abstractrange::AbstractRange;
use crate::dom::bindings::codegen::Bindings::HighlightBinding::{HighlightMethods, HighlightType};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::window::Window;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::like::Setlike;
use script_bindings::reflector::{Reflector, reflect_dom_object_with_proto};
use std::cell::Cell;

#[dom_struct]
pub(crate) struct Highlight {
    reflector: Reflector,
    order: DomRefCell<InsertionOrder>,
    ranges: DomRefCell<Vec<Dom<AbstractRange>>>,
    priority: Cell<i32>,
    kind: Cell<HighlightType>,
}

impl Highlight {
    pub(super) fn ranges(&self) -> script_bindings::cell::Ref<'_, Vec<Dom<AbstractRange>>> {
        self.ranges.borrow()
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

impl HighlightMethods<crate::DomTypeHolder> for Highlight {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        initial: &[&AbstractRange],
    ) -> DomRoot<Self> {
        let mut ranges = vec![];
        for &range in initial {
            let range = Dom::from_ref(range);
            if !ranges.contains(&range) {
                ranges.push(range);
            }
        }
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                order: DomRefCell::new(InsertionOrder::new(ranges.len())),
                ranges: DomRefCell::new(ranges),
                priority: Cell::new(0),
                kind: Cell::new(HighlightType::Highlight),
            }),
            window,
            proto,
        )
    }
    fn Size(&self) -> u32 {
        self.ranges.borrow().len() as u32
    }
    fn Priority(&self) -> i32 {
        self.priority.get()
    }
    fn SetPriority(&self, cx: &mut JSContext, value: i32) {
        if self.priority.replace(value) != value {
            self.invalidate(cx);
        }
    }
    fn Type(&self) -> HighlightType {
        self.kind.get()
    }
    fn SetType(&self, cx: &mut JSContext, value: HighlightType) {
        if self.kind.replace(value) != value {
            self.invalidate(cx);
        }
    }
}

impl Setlike for Highlight {
    type Key = DomRoot<AbstractRange>;
    fn next_live_entry(&self, _: &mut JSContext, cursor: u64) -> Option<(u32, u64)> {
        self.order.borrow().next_entry(cursor)
    }
    fn get_index(&self, _: &mut JSContext, index: u32) -> Option<Self::Key> {
        self.ranges
            .borrow()
            .get(index as usize)
            .map(|range| DomRoot::from_ref(&**range))
    }
    fn size(&self, _: &mut JSContext) -> u32 {
        self.Size()
    }
    fn has(&self, _: &mut JSContext, key: Self::Key) -> bool {
        self.ranges.borrow().contains(&Dom::from_ref(&*key))
    }
    fn add(&self, cx: &mut JSContext, key: Self::Key) {
        let range = Dom::from_ref(&*key);
        if !self.ranges.borrow().contains(&range) {
            self.ranges.borrow_mut().push(range);
            self.order.borrow_mut().append();
            self.invalidate(cx);
        }
    }
    fn clear(&self, cx: &mut JSContext) {
        self.ranges.borrow_mut().clear();
        self.order.borrow_mut().ids.clear();
        self.invalidate(cx);
    }
    fn delete(&self, cx: &mut JSContext, key: Self::Key) -> bool {
        let index = self.ranges.borrow().iter().position(|r| **r == *key);
        let Some(index) = index else { return false };
        self.ranges.borrow_mut().remove(index);
        self.order.borrow_mut().ids.remove(index);
        self.invalidate(cx);
        true
    }
}

// JS iterators remember the next insertion, not the next array offset.
// Removing a visited entry must not skip an unvisited entry. Deleted
// objects are released immediately, even while an iterator is alive.
#[derive(Default, JSTraceable, MallocSizeOf)]
pub(super) struct InsertionOrder {
    pub(super) ids: Vec<u64>,
    next: u64,
}

impl InsertionOrder {
    fn new(size: usize) -> Self {
        Self {
            ids: (0..size as u64).collect(),
            next: size as u64,
        }
    }
    pub(super) fn append(&mut self) {
        self.ids.push(self.next);
        self.next += 1;
    }
    pub(super) fn next_entry(&self, cursor: u64) -> Option<(u32, u64)> {
        let index = self.ids.partition_point(|id| *id < cursor);
        self.ids.get(index).map(|id| (index as u32, id + 1))
    }
}
