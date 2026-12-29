/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGStyleElementBinding::SVGStyleElementMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::css::stylesheet::StyleSheet as DOMStyleSheet;
use crate::dom::document::Document;
use crate::dom::element::ElementCreator;
use crate::dom::html::htmlstyleelement::{StyleBlock, StyleBlockOwner};
use crate::dom::node::Node;
use crate::dom::svg::svgelement::SVGElement;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use js::rust::HandleObject;
use std::rc::Rc;
use stylo_dom::ElementState;

#[dom_struct]
pub(crate) struct SVGStyleElement {
    svgelement: SVGElement,
    block: StyleBlock,
}

impl SVGStyleElement {
    pub(crate) fn block_data(&self) -> &StyleBlock {
        &self.block
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
        creator: ElementCreator,
    ) -> DomRoot<SVGStyleElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(Self {
                svgelement: SVGElement::new_inherited_with_state(
                    ElementState::empty(),
                    local_name,
                    prefix,
                    document,
                ),
                block: StyleBlock::new(creator),
            }),
            document,
            proto,
        )
    }

    pub(crate) fn style_is_render_blocking(&self) -> bool {
        false
    }
}

impl SVGStyleElementMethods<crate::DomTypeHolder> for SVGStyleElement {
    /// <https://drafts.csswg.org/cssom/#dom-linkstyle-sheet>
    fn GetSheet(&self, cx: &mut JSContext) -> Option<DomRoot<DOMStyleSheet>> {
        self.get_cssom_stylesheet(cx).map(DomRoot::upcast)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-style-disabled>
    fn Disabled(&self, cx: &mut JSContext) -> bool {
        self.get_cssom_stylesheet(cx)
            .is_some_and(|sheet| sheet.disabled())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-style-disabled>
    fn SetDisabled(&self, cx: &mut js::context::JSContext, value: bool) {
        if let Some(sheet) = self.get_cssom_stylesheet(cx) {
            sheet.set_disabled(cx.no_gc(), value);
        }
    }

    make_getter!(Type, "type");

    make_setter!(SetType, "type");

    // <https://html.spec.whatwg.org/multipage/#attr-style-media>
    make_getter!(Media, "media");

    // <https://html.spec.whatwg.org/multipage/#attr-style-media>
    make_setter!(SetMedia, "media");

    make_getter!(Title, "title");
    make_setter!(SetTitle, "title");
}
