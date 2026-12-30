/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::HTMLTemplateElementBinding::HTMLTemplateElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::element::Element;
use crate::dom::html::htmlhtmlelement::HTMLHtmlElement;
use crate::dom::html::htmltemplateelement::HTMLTemplateElement;
use crate::dom::node::Node;
use crate::dom::sanitizer::{Sanitizer, SanitizerMember};
use js::context::JSContext;

#[derive(Clone, Copy)]
pub(crate) enum Position {
    Before,
    After,
    ReplaceWith,
    Prepend,
    Append,
}

/// <https://html.spec.whatwg.org/multipage/#filter-and-pre-insert-html>
/// <https://html.spec.whatwg.org/multipage/#filter-and-replace-with-html>
pub(crate) fn insert(
    cx: &mut JSContext,
    node: &Node,
    position: Position,
    html: DOMString,
    options: &impl SanitizerMember,
    safe: bool,
) -> ErrorResult {
    let parent = match position {
        Position::Prepend | Position::Append => {
            if let Some(template) = node.downcast::<HTMLTemplateElement>() {
                DomRoot::upcast(template.Content(cx))
            } else {
                DomRoot::from_ref(node)
            }
        },
        _ => {
            let Some(parent) = node.GetParentNode() else {
                return Ok(());
            };
            if parent.is::<HTMLTemplateElement>() {
                return Err(Error::HierarchyRequest(None));
            }
            parent
        },
    };
    if parent.is::<HTMLHtmlElement>() {
        return Err(Error::HierarchyRequest(None));
    }
    let context = if let Some(element) = parent.downcast::<Element>() {
        DomRoot::from_ref(element)
    } else {
        parent
            .downcast::<DocumentFragment>()
            .and_then(DocumentFragment::host)
            .ok_or(Error::HierarchyRequest(None))?
    };
    let child = match position {
        Position::Before => Some(DomRoot::from_ref(node)),
        Position::After => node.GetNextSibling(),
        Position::Prepend => parent.GetFirstChild(),
        Position::Append | Position::ReplaceWith => None,
    };
    let Some(fragment) =
        Sanitizer::parse_for_insertion(cx, &parent, &context, html, options, safe)?
    else {
        return Ok(());
    };
    if matches!(position, Position::ReplaceWith) {
        parent.ReplaceChild(cx, &fragment, node)?;
    } else {
        parent.InsertBefore(cx, &fragment, child.as_deref())?;
    }
    Ok(())
}

// WebIDL exposes these pairs on Element, ShadowRoot and CharacterData.
// Trusted Types policy callbacks can move the node, so resolve its parent
// only after the unsafe method has obtained compliant input.
macro_rules! html_methods {
    ($safe:ident, $unsafe:ident, $position:ident, $sink:literal) => {
        fn $safe(
            &self,
            cx: &mut JSContext,
            html: DOMString,
            options: &SetHTMLOptions,
        ) -> ErrorResult {
            use crate::dom::security::html_insertion::{Position, insert};
            insert(cx, self.upcast(), Position::$position, html, options, true)
        }
        fn $unsafe(
            &self,
            cx: &mut JSContext,
            html: TrustedHTMLOrString,
            options: SetHTMLUnsafeOptionsOrTrustedHTMLParserOptions,
        ) -> ErrorResult {
            use crate::dom::node::NodeTraits;
            use crate::dom::security::html_insertion::{Position, insert};
            use crate::dom::trustedtypes::trustedtypepolicyfactory::TrustedTypePolicyFactory;
            let (html, options) = TrustedTypePolicyFactory::get_trusted_type_compliant_input(
                cx,
                &self.owner_global(),
                html,
                options,
                $sink,
                None,
                None,
            )?;
            insert(
                cx,
                self.upcast(),
                Position::$position,
                html,
                &options,
                false,
            )
        }
    };
}
pub(crate) use html_methods;
