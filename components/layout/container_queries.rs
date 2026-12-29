/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use app_units::Au;
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::Mutex;
use rustc_hash::FxHashSet;
use style::dom::OpaqueNode;
use style::properties::ComputedValues;
use style::values::computed::ContainerType;
use style::values::specified::box_::{DisplayInside, DisplayOutside};

use crate::cell::WeakRefCell;
use crate::dom::{DOMLayoutData, LayoutBox};

#[derive(Default, MallocSizeOf)]
pub(crate) struct QuerySize {
    pub dimensions: (Option<Au>, Option<Au>),
    vertical: bool,
    width: bool,
    height: bool,
}

struct Container {
    node: OpaqueNode,
    layout_box: WeakRefCell<Option<LayoutBox>>,
    size: WeakRefCell<QuerySize>,
}

/// Neither a detached DOM node nor an obsolete box tree should stay alive
/// because its dimensions were needed in an earlier style traversal.
#[derive(Default)]
pub(crate) struct QueryContainers(Mutex<Vec<Container>>);

/// Tables and internal table boxes (unlike table captions) cannot apply
/// size containment, even when container-type has a non-normal computed value.
pub(crate) fn allows_size_containment(style: &ComputedValues) -> bool {
    let display = style.get_box().get_display();
    display.inside() != DisplayInside::Table && display.outside() != DisplayOutside::InternalTable
}

impl QueryContainers {
    pub fn track(&self, node: OpaqueNode, data: &DOMLayoutData, style: &ComputedValues) {
        let kind = *style.get_box().get_container_type();
        let both = kind.intersects(ContainerType::SIZE);
        if !both && !kind.intersects(ContainerType::INLINE_SIZE) {
            if data.0.borrow().query_size.is_some() {
                data.0.borrow_mut().query_size = None;
            }
            return;
        }
        let mut inner = data.0.borrow_mut();
        if inner.query_size.is_none() {
            let size = crate::cell::ArcRefCell::<QuerySize>::default();
            self.0.lock().push(Container {
                node,
                layout_box: inner.self_box.downgrade(),
                size: size.downgrade(),
            });
            inner.query_size = Some(size);
        }
        let mut size = inner.query_size.as_ref().unwrap().borrow_mut();
        let eligible = allows_size_containment(style);
        let vertical = style.writing_mode.is_vertical();
        // Logical queries can change even when physical dimensions do not.
        if vertical != size.vertical {
            size.dimensions = (None, None);
            size.vertical = vertical;
        }
        size.width = eligible && (both || !vertical);
        size.height = eligible && (both || vertical);
    }

    pub fn refresh(&self) -> FxHashSet<OpaqueNode> {
        let mut changed = FxHashSet::default();
        self.0.lock().retain(|container| {
            let (Some(layout_box), Some(size)) =
                (container.layout_box.upgrade(), container.size.upgrade())
            else {
                return false;
            };
            let mut size = size.borrow_mut();
            let dimensions = layout_box
                .borrow()
                .as_ref()
                .and_then(|layout_box| {
                    layout_box
                        .with_base(|base| {
                            let fragments = base.fragments();
                            let fragment = fragments.first()?.retrieve_box_fragment()?;
                            if fragment.with_style().is_inline_box() {
                                return None;
                            }
                            let content = fragment.content_rect().size;
                            Some((
                                size.width.then_some(content.width),
                                size.height.then_some(content.height),
                            ))
                        })
                        .flatten()
                })
                .unwrap_or_default();
            if size.dimensions != dimensions {
                changed.insert(container.node);
                size.dimensions = dimensions;
            }
            true
        });
        changed
    }
}
