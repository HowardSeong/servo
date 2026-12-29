/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Namespace-aware XML output for DOM serialization and inline SVG images.
use html5ever::{Namespace, ns};
use script_bindings::codegen::InheritTypes::TextTypeId;
use xml5ever::serialize::TraversalScope;

use super::html::{SerializationCommand, SerializationIterator};
use crate::dom::bindings::inheritance::{Castable, CharacterDataTypeId, NodeTypeId};
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::documenttype::DocumentType;
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::processinginstruction::ProcessingInstruction;

struct OpenTag {
    name: String,
    default_namespace: Namespace,
    binding_start: usize,
    empty: bool,
}

#[derive(Default)]
struct XmlWriter {
    output: String,
    tags: Vec<OpenTag>,
    bindings: Vec<(String, String)>,
    generated: usize,
}

fn escape(output: &mut String, text: &str, attribute: bool) {
    for ch in text.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' if attribute => output.push_str("&quot;"),
            '\t' if attribute => output.push_str("&#x9;"),
            '\n' if attribute => output.push_str("&#xA;"),
            '\r' if attribute => output.push_str("&#xD;"),
            _ => output.push(ch),
        }
    }
}

impl XmlWriter {
    fn attribute(&mut self, name: &str, value: &str) {
        self.output.push(' ');
        self.output.push_str(name);
        self.output.push_str("=\"");
        escape(&mut self.output, value, true);
        self.output.push('"');
    }

    fn prefix_for(&self, uri: &str) -> Option<String> {
        if uri == &*ns!(xml) {
            return Some("xml".into());
        }
        self.bindings
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, (prefix, bound))| {
                (bound == uri && !self.bindings[i + 1..].iter().any(|(p, _)| p == prefix))
                    .then(|| prefix.clone())
            })
    }

    fn generate_prefix(&mut self) -> String {
        loop {
            self.generated += 1;
            let prefix = format!("ns{}", self.generated);
            if !self.bindings.iter().any(|(p, _)| *p == prefix) {
                return prefix;
            }
        }
    }

    fn declare(&mut self, prefix: String, uri: &str) {
        self.attribute(&format!("xmlns:{prefix}"), uri);
        self.bindings.push((prefix, uri.into()));
    }

    fn start(&mut self, element: &Element) {
        let binding_start = self.bindings.len();
        let mut default_namespace = self
            .tags
            .last()
            .map_or_else(|| ns!(), |parent| parent.default_namespace.clone());
        let attrs = element.attrs().borrow();
        let mut explicit_default = None;
        // Declarations apply throughout a start tag, even before their position.
        for attr in attrs.iter() {
            if attr.prefix().is_some_and(|p| &**p == "xmlns") {
                self.bindings
                    .push((attr.local_name().to_string(), attr.value().to_string()));
            } else if &**attr.local_name() == "xmlns" && attr.prefix().is_none_or(|p| p.is_empty())
            {
                explicit_default = Some(attr.value().to_string());
            }
        }
        let uri = element.namespace();
        let local = element.local_name();
        let mut declaration = None;
        let mut write_default = false;
        let name = if uri == &default_namespace {
            local.to_string()
        } else if let Some(prefix) = self.prefix_for(uri) {
            format!("{prefix}:{local}")
        } else if let Some(prefix) = element.prefix().as_ref().filter(|p| !p.is_empty()) {
            let mut prefix = prefix.to_string();
            if self.bindings[binding_start..]
                .iter()
                .any(|(p, _)| *p == prefix)
            {
                prefix = self.generate_prefix();
            }
            let name = format!("{prefix}:{local}");
            declaration = Some(prefix);
            name
        } else {
            default_namespace = uri.clone();
            write_default = true;
            local.to_string()
        };
        self.output.push('<');
        self.output.push_str(&name);
        if write_default {
            self.attribute("xmlns", uri);
        } else if let Some(default) = explicit_default
            && name.contains(':')
        {
            default_namespace = Namespace::from(default.as_str());
            self.attribute("xmlns", &default);
        }
        if let Some(prefix) = declaration {
            self.declare(prefix, uri);
        }
        for attr in attrs.iter() {
            let local = attr.local_name();
            let value = attr.value();
            let namespace = attr.namespace();
            if attr.prefix().is_some_and(|p| &**p == "xmlns") {
                self.attribute(&format!("xmlns:{local}"), &value);
            } else if &**local == "xmlns" && attr.prefix().is_none_or(|p| p.is_empty()) {
                continue;
            } else if namespace.is_empty() {
                self.attribute(local, &value);
            } else {
                let prefix = self.prefix_for(namespace).unwrap_or_else(|| {
                    let prefix = attr
                        .prefix()
                        .map(|prefix| prefix.to_string())
                        .filter(|prefix| {
                            !prefix.is_empty() && prefix != "xml" && prefix != "xmlns" &&
                                !self.bindings.iter().any(|(p, _)| p == prefix)
                        })
                        .unwrap_or_else(|| self.generate_prefix());
                    self.declare(prefix.clone(), namespace);
                    prefix
                });
                self.attribute(&format!("{prefix}:{local}"), &value);
            }
        }
        let empty = element.upcast::<Node>().children_count() == 0
            && (uri != &ns!(html) || element.is_void());
        if empty {
            self.output
                .push_str(if uri == &ns!(html) { " /" } else { "/" });
        }
        self.output.push('>');
        self.tags.push(OpenTag {
            name,
            default_namespace,
            binding_start,
            empty,
        });
    }

    fn end(&mut self) {
        let tag = self.tags.pop().expect("balanced DOM traversal");
        self.bindings.truncate(tag.binding_start);
        if !tag.empty {
            self.output.push_str("</");
            self.output.push_str(&tag.name);
            self.output.push('>');
        }
    }

    fn other(&mut self, node: &Node) {
        let output = &mut self.output;
        if let Some(doctype) = node.downcast::<DocumentType>() {
            output.push_str("<!DOCTYPE ");
            output.push_str(&doctype.name().str());
            let public = doctype.public_id().str();
            let system = doctype.system_id().str();
            if !public.is_empty() {
                output.push_str(" PUBLIC \"");
                output.push_str(&public);
                output.push('"');
            } else if !system.is_empty() {
                output.push_str(" SYSTEM");
            }
            if !system.is_empty() {
                output.push_str(" \"");
                output.push_str(&system);
                output.push('"');
            }
            output.push('>');
        } else if let Some(data) = node.downcast::<CharacterData>() {
            let text = data.data();
            match node.type_id() {
                NodeTypeId::CharacterData(CharacterDataTypeId::Text(TextTypeId::CDATASection)) => {
                    output.push_str("<![CDATA[");
                    output.push_str(&text);
                    output.push_str("]]>");
                },
                NodeTypeId::CharacterData(CharacterDataTypeId::Comment) => {
                    output.push_str("<!--");
                    output.push_str(&text);
                    output.push_str("-->");
                },
                NodeTypeId::CharacterData(CharacterDataTypeId::ProcessingInstruction) => {
                    output.push_str("<?");
                    output.push_str(
                        &node
                            .downcast::<ProcessingInstruction>()
                            .unwrap()
                            .target()
                            .str(),
                    );
                    output.push(' ');
                    output.push_str(&text);
                    output.push_str("?>");
                },
                _ => escape(output, &text, false),
            }
        }
    }
}

/// <https://w3c.github.io/DOM-Parsing/#dfn-xml-serialization>
pub(crate) fn serialize_xml(node: &Node, scope: TraversalScope) -> DOMString {
    let mut writer = XmlWriter::default();
    for command in SerializationIterator::for_xml(node, scope) {
        match command {
            SerializationCommand::OpenElement(element) => writer.start(&element),
            SerializationCommand::CloseElement(_) => writer.end(),
            SerializationCommand::SerializeNonelement(node) => writer.other(&node),
            SerializationCommand::SerializeShadowRoot(_) => unreachable!(),
        }
    }
    DOMString::from(writer.output)
}
