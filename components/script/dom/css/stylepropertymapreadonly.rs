/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::types::{CSSStyleDeclaration, Window};
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsval::UndefinedValue;
use js::rust::MutableHandleValue;
use script_bindings::error::{Error, Fallible};
use std::cmp::Ordering;
use std::iter::Iterator;
use style::properties::PropertyId;

use dom_struct::dom_struct;
use rustc_hash::FxBuildHasher;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use style::custom_properties;
use stylo_atoms::Atom;

use super::cssstylevalue::CSSStyleValue;
use crate::dom::bindings::codegen::Bindings::StylePropertyMapReadOnlyBinding::StylePropertyMapReadOnlyMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::HashMapTracedValues;
use crate::dom::globalscope::GlobalScope;

#[dom_struct]
pub(crate) struct StylePropertyMapReadOnly {
    reflector: Reflector,
    declaration: Option<Dom<CSSStyleDeclaration>>,
    entries: HashMapTracedValues<Atom, Dom<CSSStyleValue>, FxBuildHasher>,
}

impl StylePropertyMapReadOnly {
    fn new_inherited<Entries>(entries: Entries) -> StylePropertyMapReadOnly
    where
        Entries: IntoIterator<Item = (Atom, Dom<CSSStyleValue>)>,
    {
        StylePropertyMapReadOnly {
            reflector: Reflector::new(),
            declaration: None,
            entries: HashMapTracedValues(entries.into_iter().collect()),
        }
    }

    pub(crate) fn from_iter<Entries>(
        cx: &mut js::context::JSContext,
        global: &GlobalScope,
        entries: Entries,
    ) -> DomRoot<StylePropertyMapReadOnly>
    where
        Entries: IntoIterator<Item = (Atom, String)>,
    {
        let mut keys = Vec::new();
        rooted_vec!(let mut values);
        let iter = entries.into_iter();
        let (lo, _) = iter.size_hint();
        keys.reserve(lo);
        values.reserve(lo);
        for (key, value) in iter {
            let value = CSSStyleValue::new(cx, global, value);
            keys.push(key);
            values.push(Dom::from_ref(&*value));
        }
        let iter = keys.into_iter().zip(values.iter().cloned());
        reflect_dom_object(
            cx,
            Box::new(StylePropertyMapReadOnly::new_inherited(iter)),
            global,
        )
    }
}

impl StylePropertyMapReadOnly {
    pub(super) fn live(declaration: &CSSStyleDeclaration) -> Self {
        let mut map = Self::new_inherited(std::iter::empty());
        map.declaration = Some(Dom::from_ref(declaration));
        map
    }

    pub(crate) fn computed(
        cx: &mut JSContext,
        window: &Window,
        declaration: &CSSStyleDeclaration,
    ) -> DomRoot<Self> {
        reflect_dom_object(cx, Box::new(Self::live(declaration)), window)
    }

    pub(super) fn declaration(&self) -> &CSSStyleDeclaration {
        self.declaration
            .as_deref()
            .expect("mutable maps have a declaration")
    }

    pub(super) fn validate(property: &DOMString) -> Fallible<PropertyId> {
        PropertyId::parse_enabled_for_all_content(&property.str())
            .map_err(|_| Error::Type(c"Unknown CSS property".to_owned()))
    }

    fn values(
        &self,
        cx: &mut JSContext,
        property: DOMString,
    ) -> Fallible<Vec<DomRoot<CSSStyleValue>>> {
        let Some(declaration) = self.declaration.as_deref() else {
            return Ok(self
                .entries
                .get(&Atom::from(property))
                .map(|v| v.as_rooted())
                .into_iter()
                .collect());
        };
        let id = Self::validate(&property)?;
        let shorthand = id.as_shorthand().is_ok();
        let text = declaration.typed_property_value(cx, id).to_string();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let global = self.global();
        if shorthand {
            return Ok(vec![CSSStyleValue::for_property(
                cx,
                &global,
                &property.str(),
                text,
            )]);
        }
        let property = property.to_string().to_ascii_lowercase();
        let mut values = Vec::new();
        let mut push = |value: &str| {
            values.push(CSSStyleValue::reify(cx, &global, &property, value));
        };
        if is_list(&property) {
            let mut parser = cssparser::Parser::new(&text);
            parser
                .parse_comma_separated(|item| {
                    let start = item.position();
                    while item.next_including_whitespace_and_comments().is_ok() {}
                    push(item.slice_from(start).trim());
                    Ok::<_, cssparser::ParseError<()>>(())
                })
                .map_err(|_| Error::Type(c"Invalid property list".to_owned()))?;
        } else {
            push(&text);
        }
        Ok(values)
    }
}

pub(super) fn is_list(property: &str) -> bool {
    matches!(
        property,
        "animation-delay"
            | "animation-direction"
            | "animation-duration"
            | "animation-fill-mode"
            | "animation-iteration-count"
            | "animation-name"
            | "animation-play-state"
            | "animation-timing-function"
            | "background-attachment"
            | "background-clip"
            | "background-image"
            | "background-origin"
            | "background-position"
            | "background-repeat"
            | "background-size"
            | "transition-delay"
            | "transition-duration"
            | "transition-property"
            | "transition-timing-function"
            | "box-shadow"
            | "text-shadow"
            | "will-change"
            | "mask-image"
    )
}

impl StylePropertyMapReadOnlyMethods<crate::DomTypeHolder> for StylePropertyMapReadOnly {
    fn Get(
        &self,
        cx: &mut JSContext,
        property: DOMString,
        mut result: MutableHandleValue,
    ) -> Fallible<()> {
        match self.values(cx, property)?.first() {
            Some(value) => value.to_jsval(cx, result),
            None => result.set(UndefinedValue()),
        }
        Ok(())
    }
    fn GetAll(
        &self,
        cx: &mut JSContext,
        property: DOMString,
    ) -> Fallible<Vec<DomRoot<CSSStyleValue>>> {
        self.values(cx, property)
    }
    fn Has(&self, cx: &mut JSContext, property: DOMString) -> Fallible<bool> {
        if let Some(declaration) = self.declaration.as_deref() {
            return Ok(!declaration
                .typed_property_value(cx, Self::validate(&property)?)
                .is_empty());
        }
        Ok(self.entries.contains_key(&Atom::from(property)))
    }
    fn Size(&self, cx: &mut JSContext) -> u32 {
        self.declaration
            .as_deref()
            .map_or_else(|| self.entries.0.len() as u32, |style| style.Length(cx))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymapreadonly-getproperties>
    fn GetProperties(&self) -> Vec<DOMString> {
        let mut result: Vec<DOMString> = self
            .entries
            .0
            .keys()
            .map(|key| TracedDOMString::from(key.clone()).root())
            .collect();
        // https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymap-getproperties
        // requires this sort order
        result.sort_by(|key1, key2| {
            if let Ok(key1) = custom_properties::parse_name(&key1.str()) {
                if let Ok(key2) = custom_properties::parse_name(&key2.str()) {
                    key1.cmp(key2)
                } else {
                    Ordering::Greater
                }
            } else if custom_properties::parse_name(&key2.str()).is_ok() {
                Ordering::Less
            } else {
                key1.cmp(key2)
            }
        });
        result
    }
}

impl crate::dom::bindings::iterable::Iterable for StylePropertyMapReadOnly {
    type Key = DOMString;
    type Value = Vec<DomRoot<CSSStyleValue>>;

    fn get_iterable_length(&self, cx: &mut JSContext) -> u32 {
        self.Size(cx)
    }

    fn get_key_at_index(&self, cx: &mut JSContext, index: u32) -> DOMString {
        if let Some(style) = self.declaration.as_deref() {
            return style.Item(cx, index);
        }
        self.GetProperties()
            .into_iter()
            .nth(index as usize)
            .unwrap_or_default()
    }

    fn get_value_at_index(&self, cx: &mut JSContext, index: u32) -> Self::Value {
        let key = self.get_key_at_index(cx, index);
        self.values(cx, key).unwrap_or_default()
    }
}
