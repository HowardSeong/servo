/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSUnparsedValueBinding::CSSUnparsedValueMethods;
use crate::dom::bindings::codegen::Bindings::CSSVariableReferenceValueBinding::CSSVariableReferenceValueMethods;
use crate::dom::bindings::codegen::UnionTypes::USVStringOrCSSVariableReferenceValue as Segment;
use crate::dom::types::{CSSStyleValue, CSSVariableReferenceValue, Window};
use cssparser::{Parser, TokenSerializationType};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, ErrorResult};
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::USVString;

#[derive(JSTraceable, MallocSizeOf)]
enum Entry {
    Text(String),
    Variable(Dom<CSSVariableReferenceValue>),
}

impl From<Segment> for Entry {
    fn from(segment: Segment) -> Self {
        match segment {
            Segment::USVString(text) => Self::Text(text.0),
            Segment::CSSVariableReferenceValue(value) => Self::Variable(Dom::from_ref(&*value)),
        }
    }
}

#[dom_struct]
pub(crate) struct CSSUnparsedValue {
    style: CSSStyleValue,
    members: DomRefCell<Vec<Entry>>,
}

impl CSSUnparsedValue {
    pub(super) fn from_text(cx: &mut JSContext, window: &Window, text: &str) -> DomRoot<Self> {
        Self::parse_fragments(cx, window, text, 0)
    }

    fn parse_fragments(
        cx: &mut JSContext,
        window: &Window,
        text: &str,
        depth: u32,
    ) -> DomRoot<Self> {
        let mut parser = Parser::new(text);
        let mut start = parser.position();
        let mut members = Vec::new();
        while depth < 128 {
            let before = parser.position();
            let Ok(token) = parser.next_including_whitespace_and_comments() else {
                break;
            };
            let is_comment = matches!(token, cssparser::Token::Comment(_));
            let is_var = matches!(token,cssparser::Token::Function(name) if name.eq_ignore_ascii_case("var"));
            if !is_comment && !is_var {
                continue;
            }
            let variable = if is_var {
                let result = parser.parse_nested_block(|arguments| {
                    let name = arguments.expect_ident_cloned()?;
                    let fallback = if arguments.try_parse(|p| p.expect_comma()).is_ok() {
                        let position = arguments.position();
                        while arguments.next_including_whitespace_and_comments().is_ok() {}
                        Some(Self::parse_fragments(
                            cx,
                            window,
                            arguments.slice_from(position),
                            depth + 1,
                        ))
                    } else {
                        None
                    };
                    Ok::<_, cssparser::ParseError<()>>((name, fallback))
                });
                let Ok((name, fallback)) = result else {
                    continue;
                };
                let Ok(reference) = CSSVariableReferenceValue::Constructor(
                    cx,
                    window,
                    None,
                    USVString(name.to_string()),
                    fallback.as_deref(),
                ) else {
                    continue;
                };
                Some(reference)
            } else {
                None
            };
            let fragment = parser.slice(start..before);
            if !fragment.is_empty() {
                members.push(Segment::USVString(USVString(fragment.to_owned())));
            }
            if let Some(reference) = variable {
                members.push(Segment::CSSVariableReferenceValue(reference));
            }
            start = parser.position();
        }
        let tail = &text[start.byte_index()..];
        if !tail.is_empty() {
            members.push(Segment::USVString(USVString(tail.to_owned())));
        }
        Self::Constructor(cx, window, None, members)
    }

    pub(super) fn serialize(&self) -> String {
        let mut text = String::new();
        if self.write_segments(&mut text, &mut Vec::new()).is_none() {
            text.clear();
        }
        text
    }

    fn write_segments(&self, out: &mut String, path: &mut Vec<*const Self>) -> Option<()> {
        // A mutable segment can point back to an ancestor through its fallback.
        if path.len() >= 128 || path.contains(&(self as *const Self)) {
            return None;
        }
        path.push(self);
        let mut previous = TokenSerializationType::Nothing;
        for entry in self.members.borrow().iter() {
            match entry {
                Entry::Text(text) => {
                    let mut parser = Parser::new(text);
                    if let Ok(first) = parser.next_including_whitespace_and_comments() {
                        if previous.needs_separator_when_before(first.serialization_type()) {
                            out.push_str("/**/");
                        }
                        previous = first.serialization_type();
                        while let Ok(token) = parser.next_including_whitespace_and_comments() {
                            previous = token.serialization_type();
                        }
                    }
                    out.push_str(text);
                },
                Entry::Variable(reference) => {
                    if previous.needs_separator_when_before(TokenSerializationType::Function) {
                        out.push_str("/**/");
                    }
                    out.push_str("var(");
                    cssparser::serialize_identifier(&reference.Variable().0, out).ok()?;
                    if let Some(fallback) = reference.GetFallback() {
                        out.push(',');
                        fallback.write_segments(out, path)?;
                    }
                    out.push(')');
                    previous = TokenSerializationType::Nothing;
                },
            }
            if out.len() > 16 * 1024 * 1024 {
                return None;
            }
        }
        path.pop();
        Some(())
    }
}

impl CSSUnparsedValueMethods<crate::DomTypeHolder> for CSSUnparsedValue {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        members: Vec<Segment>,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                style: CSSStyleValue::new_inherited(String::new()),
                members: DomRefCell::new(members.into_iter().map(Entry::from).collect()),
            }),
            window,
            proto,
        )
    }
    fn Length(&self) -> u32 {
        self.members.borrow().len() as u32
    }
    fn IndexedGetter(&self, index: u32) -> Option<Segment> {
        self.members
            .borrow()
            .get(index as usize)
            .map(|entry| match entry {
                Entry::Text(text) => Segment::USVString(USVString(text.clone())),
                Entry::Variable(reference) => {
                    Segment::CSSVariableReferenceValue(reference.as_rooted())
                },
            })
    }
    fn IndexedSetter(&self, index: u32, value: Segment) -> ErrorResult {
        let mut members = self.members.borrow_mut();
        if index as usize == members.len() {
            members.push(value.into());
        } else if let Some(entry) = members.get_mut(index as usize) {
            *entry = value.into();
        } else {
            return Err(Error::Range(c"Index out of range".to_owned()));
        }
        Ok(())
    }
}
