/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::CaretPositionBinding::CaretPositionMethods;
use crate::dom::bindings::codegen::Bindings::RangeBinding::RangeMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::domrect::DOMRect;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::htmltextareaelement::HTMLTextAreaElement;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::range::Range;

#[dom_struct]
pub(crate) struct CaretPosition {
    reflector: Reflector,
    node: Dom<Node>,
    offset: u32,
}

impl CaretPosition {
    pub(crate) fn new(cx: &mut JSContext, node: &Node, offset: u32) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                node: Dom::from_ref(node),
                offset,
            }),
            node.owner_window()
                .upcast::<crate::dom::globalscope::GlobalScope>(),
        )
    }
}

impl CaretPositionMethods<crate::DomTypeHolder> for CaretPosition {
    fn OffsetNode(&self) -> DomRoot<Node> {
        DomRoot::from_ref(&self.node)
    }

    fn Offset(&self) -> u32 {
        if self
            .node
            .downcast::<HTMLInputElement>()
            .is_some_and(|input| !input.is_textual_or_password())
        {
            return 0;
        }
        self.offset
    }

    fn GetClientRect(&self, cx: &mut JSContext) -> Option<DomRoot<DOMRect>> {
        let node = self
            .node
            .downcast::<HTMLTextAreaElement>()
            .and_then(HTMLTextAreaElement::editor_text)
            .or_else(|| {
                self.node
                    .downcast::<HTMLInputElement>()
                    .and_then(HTMLInputElement::editor_text)
            })
            .unwrap_or_else(|| self.OffsetNode());
        let offset = self.Offset();
        if !node.is_connected() || offset > node.len() {
            return None;
        }
        let range = Range::new(cx, &node.owner_doc(), &node, offset, &node, offset);
        Some(range.GetBoundingClientRect(cx))
    }
}
