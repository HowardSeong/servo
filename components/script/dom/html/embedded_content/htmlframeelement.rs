/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::codegen::GenericBindings::HTMLFrameElementBinding::HTMLFrameElement_Binding::HTMLFrameElementMethods;

use crate::dom::bindings::codegen::Bindings::HTMLIFrameElementBinding::HTMLIFrameElementMethods;
use crate::dom::bindings::codegen::Bindings::ShadowRootBinding::{
    ShadowRootMode, SlotAssignmentMode,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::htmliframeelement::HTMLIFrameElement;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{Node, NodeTraits, UnbindContext};
use crate::dom::shadowroot::IsUserAgentWidget;
use crate::dom::windowproxy::WindowProxy;

#[dom_struct]
pub(crate) struct HTMLFrameElement {
    htmlelement: HTMLElement,
    child: MutNullableDom<HTMLIFrameElement>,
}

impl HTMLFrameElement {
    fn sync_attribute(&self, cx: &mut JSContext, name: &LocalName) {
        let Some(child) = self.child.get() else {
            return;
        };
        let target = child.upcast::<Element>();
        if let Some(value) = self.upcast::<Element>().get_attribute_string_value(name) {
            if *name == local_name!("name") {
                target.set_atomic_attribute(cx, name, value.into());
            } else {
                target.set_string_attribute(cx, name, value.into());
            }
        } else {
            target.remove_attribute(cx, &ns!(), name);
        }
    }

    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> HTMLFrameElement {
        HTMLFrameElement {
            htmlelement: HTMLElement::new_inherited(local_name, prefix, document),
            child: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<HTMLFrameElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLFrameElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl HTMLFrameElementMethods<crate::DomTypeHolder> for HTMLFrameElement {
    make_getter!(Name, "name");
    make_atomic_setter!(SetName, "name");
    make_getter!(Scrolling, "scrolling");
    make_setter!(SetScrolling, "scrolling");
    make_url_getter!(Src, "src");
    make_url_setter!(SetSrc, "src");
    make_getter!(FrameBorder, "frameborder");
    make_setter!(SetFrameBorder, "frameborder");
    make_bool_getter!(NoResize, "noresize");
    make_bool_setter!(SetNoResize, "noresize");
    make_getter!(MarginHeight, "marginheight");
    make_setter!(SetMarginHeight, "marginheight");
    make_getter!(MarginWidth, "marginwidth");
    make_setter!(SetMarginWidth, "marginwidth");

    fn GetContentWindow(&self) -> Option<DomRoot<WindowProxy>> {
        self.child.get()?.GetContentWindow()
    }

    fn GetContentDocument(&self) -> Option<DomRoot<Document>> {
        self.child.get()?.GetContentDocument()
    }

    make_url_getter!(LongDesc, "longdesc");

    // https://html.spec.whatwg.org/multipage/#dom-frame-longdesc
    make_url_setter!(SetLongDesc, "longdesc");
}

impl VirtualMethods for HTMLFrameElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<HTMLElement>())
    }

    fn attribute_mutated(
        &self,
        cx: &mut JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);
        if matches!(*attr.local_name(), local_name!("src") | local_name!("name")) {
            self.sync_attribute(cx, attr.local_name());
        }
    }

    fn post_connection_steps(&self, cx: &mut JSContext) {
        self.super_type().unwrap().post_connection_steps(cx);
        if !self
            .upcast::<Node>()
            .is_connected_with_browsing_context(cx.no_gc())
            || self.child.get().is_some()
        {
            return;
        }
        // Reuse the iframe navigable, including its origin checks and teardown.
        // Create it in post-connection order so earlier scripts see no window.
        let host = self.upcast::<Element>();
        let root = match host.shadow_root() {
            Some(root) => root,
            None => {
                let Ok(root) = host.attach_shadow(
                    cx,
                    IsUserAgentWidget::Yes,
                    ShadowRootMode::Closed,
                    false,
                    false,
                    false,
                    SlotAssignmentMode::Named,
                ) else {
                    return;
                };
                root.upcast::<Node>().mark_in_ua_widget();
                root
            },
        };
        let child = HTMLIFrameElement::new(
            cx,
            local_name!("iframe"),
            None,
            &self.owner_document(),
            None,
        );
        self.child.set(Some(&child));
        self.sync_attribute(cx, &local_name!("name"));
        self.sync_attribute(cx, &local_name!("src"));
        Node::replace_all(cx, Some(child.upcast()), root.upcast());
    }

    fn unbind_from_tree(&self, cx: &mut JSContext, context: &UnbindContext) {
        if self.child.get().is_some() {
            self.child.set(None);
            if let Some(root) = self.upcast::<Element>().shadow_root() {
                Node::replace_all(cx, None, root.upcast());
            }
        }
        self.super_type().unwrap().unbind_from_tree(cx, context);
    }
}
