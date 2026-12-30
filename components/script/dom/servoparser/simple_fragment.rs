// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use html5ever::{LocalName, QualName, ns};
use js::context::JSContext;

use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, DomSlice};
use crate::dom::document::Document;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::element::{CustomElementCreationMode, Element, ElementCreator};
use crate::dom::node::Node;
use crate::dom::text::Text;

enum Token<'a> {
    Text(&'a str),
    Start(&'a str),
    Attribute(&'a str, &'a str),
    End,
}

// Only accept balanced, ordinary HTML containers in the "in body" insertion
// mode. Validate the complete input before creating DOM objects. Anything
// needing character references, normalization, error recovery, special tree
// construction or custom element reactions goes through html5ever instead.
fn scan<'a>(mut input: &'a str, mut emit: impl FnMut(Token<'a>)) -> Option<()> {
    let mut stack = [""; 64];
    let mut depth = 0;
    while !input.is_empty() {
        if !input.starts_with('<') {
            let end = input.find('<').unwrap_or(input.len());
            emit(Token::Text(&input[..end]));
            input = &input[end..];
            continue;
        }
        if let Some(end) = input.strip_prefix("</") {
            if depth == 0 {
                return None;
            }
            depth -= 1;
            input = end.strip_prefix(stack[depth])?.strip_prefix('>')?;
            emit(Token::End);
            continue;
        }
        input = &input[1..];
        let end = input.find([' ', '>'])?;
        let name = &input[..end];
        if !matches!(
            name,
            "div"
                | "span"
                | "section"
                | "article"
                | "main"
                | "aside"
                | "header"
                | "footer"
                | "nav"
                | "small"
                | "strong"
                | "em"
                | "b"
                | "i"
                | "s"
                | "u"
                | "abbr"
                | "cite"
                | "code"
                | "dfn"
                | "kbd"
                | "mark"
                | "q"
                | "samp"
                | "sub"
                | "sup"
                | "time"
                | "var"
        ) {
            return None;
        }
        *stack.get_mut(depth)? = name;
        depth += 1;
        emit(Token::Start(name));
        input = &input[end..];
        let mut seen = 0;
        while let Some(rest) = input.strip_prefix(' ') {
            let split = rest.find('=')?;
            let attribute = &rest[..split];
            let bit = match attribute {
                "class" => 1,
                "id" => 2,
                "title" => 4,
                "style" => 8,
                _ => return None,
            };
            if seen & bit != 0 {
                return None;
            }
            seen |= bit;
            let quoted = rest[split..].strip_prefix("=\"")?;
            let (value, tail) = quoted.split_once('"')?;
            emit(Token::Attribute(attribute, value));
            input = tail;
        }
        input = input.strip_prefix('>')?;
    }
    (depth == 0).then_some(())
}

fn build(
    cx: &mut JSContext,
    context: &Element,
    document: &Document,
    input: &str,
    mut append_root: impl FnMut(&mut JSContext, &Node),
) -> Option<()> {
    if !context.html_element_in_html_document()
        || !matches!(
            &**context.local_name(),
            "div"
                | "span"
                | "section"
                | "article"
                | "main"
                | "aside"
                | "header"
                | "footer"
                | "nav"
                | "body"
        )
        || input
            .bytes()
            .any(|byte| matches!(byte, b'&' | b'\r' | b'\0' | b'\n'))
    {
        return None;
    }
    scan(input, |_| {})?;
    let mut parents: Vec<DomRoot<Node>> = Vec::new();
    let mut append = |cx: &mut JSContext, parent: Option<&DomRoot<Node>>, node: &Node| {
        if let Some(parent) = parent {
            parent.append_inert_parser_child(cx, node);
        } else {
            append_root(cx, node);
        }
    };
    // The second pass uses bounded stack space even for long sibling lists.
    scan(input, |token| match token {
        Token::Text(value) => {
            let text = Text::new(cx, value.into(), document);
            append(cx, parents.last(), text.upcast());
        },
        Token::Start(name) => {
            let element = Element::create(
                cx,
                QualName::new(None, ns!(html), LocalName::from(name)),
                None,
                document,
                ElementCreator::ParserCreated(1),
                CustomElementCreationMode::Asynchronous,
                None,
            );
            append(cx, parents.last(), element.upcast());
            parents.push(DomRoot::upcast(element));
        },
        Token::Attribute(name, value) => {
            parents
                .last()
                .unwrap()
                .downcast::<Element>()
                .unwrap()
                .set_attribute_from_parser(
                    cx,
                    QualName::new(None, ns!(), LocalName::from(name)),
                    value.into(),
                );
        },
        Token::End => {
            parents.pop();
        },
    })?;
    Some(())
}

pub(crate) fn parse(
    cx: &mut JSContext,
    context: &Element,
    document: &Document,
    input: &str,
) -> Option<DomRoot<DocumentFragment>> {
    let mut fragment = None;
    build(cx, context, document, input, |cx, child| {
        fragment
            .get_or_insert_with(|| DocumentFragment::new(cx, document))
            .upcast::<Node>()
            .append_inert_parser_child(cx, child);
    })?;
    Some(fragment.unwrap_or_else(|| DocumentFragment::new(cx, document)))
}

/// No caller can observe a temporary fragment in an unsanitized innerHTML
/// assignment. Keep its top-level children detached until replacement.
pub(crate) fn try_replace(
    cx: &mut JSContext,
    context: &Element,
    target: &Node,
    input: &str,
) -> bool {
    rooted_vec!(let mut roots);
    if build(cx, context, &target.owner_doc(), input, |_, child| {
        roots.push(Dom::from_ref(child));
    })
    .is_none()
    {
        return false;
    }
    Node::replace_with_parser_nodes(cx, target, roots.as_ref_slice());
    true
}
