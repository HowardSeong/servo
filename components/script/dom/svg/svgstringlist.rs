/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::SVGStringListBinding::SVGStringListMethods;
use crate::dom::bindings::codegen::UnionTypes::TrustedHTMLOrTrustedScriptOrTrustedScriptURLOrString as TrustedTypeOrString;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct SVGStringList {
    reflector_: Reflector,
    element: Dom<Element>,
    language: bool,
    items: DomRefCell<Option<Vec<String>>>,
}

impl SVGStringList {
    pub(crate) fn new(cx: &mut JSContext, element: &Element, name: &str) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                language: name == "systemLanguage",
                items: Default::default(),
            }),
            &*element.global(),
        )
    }

    fn name(&self) -> DOMString {
        if self.language {
            "systemLanguage".into()
        } else {
            "requiredExtensions".into()
        }
    }

    pub(crate) fn invalidate(&self) {
        self.items.borrow_mut().take();
    }

    fn read<T>(&self, f: impl FnOnce(&[String]) -> T) -> T {
        let mut cache = self.items.borrow_mut();
        let values = cache.get_or_insert_with(|| {
            let Some(text) = self.element.GetAttribute(self.name()) else {
                return Vec::new();
            };
            if self.language {
                text.str()
                    .split(',')
                    .map(|item| item.trim_ascii().to_owned())
                    .collect()
            } else {
                text.str()
                    .split_ascii_whitespace()
                    .map(str::to_owned)
                    .collect()
            }
        });
        f(values)
    }

    fn write(&self, cx: &mut JSContext, values: Vec<String>) -> Fallible<()> {
        let text = values.join(if self.language { "," } else { " " });
        self.element
            .SetAttribute(cx, self.name(), TrustedTypeOrString::String(text.into()))?;
        // A list cleared via the API and a single empty language both
        // serialize as "". Keep the exact items until an attribute mutation.
        *self.items.borrow_mut() = Some(values);
        Ok(())
    }
}

impl SVGStringListMethods<crate::DomTypeHolder> for SVGStringList {
    fn Length(&self) -> u32 {
        self.read(|values| values.len() as u32)
    }
    fn NumberOfItems(&self) -> u32 {
        self.Length()
    }
    fn Clear(&self, cx: &mut JSContext) -> Fallible<()> {
        self.write(cx, Vec::new())
    }
    fn Initialize(&self, cx: &mut JSContext, item: DOMString) -> Fallible<DOMString> {
        self.write(cx, vec![item.to_string()])?;
        Ok(item)
    }
    fn GetItem(&self, index: u32) -> Fallible<DOMString> {
        self.IndexedGetter(index)?.ok_or(Error::IndexSize(None))
    }
    fn IndexedGetter(&self, index: u32) -> Fallible<Option<DOMString>> {
        Ok(self.read(|values| values.get(index as usize).map(|item| item.as_str().into())))
    }
    fn IndexedSetter(&self, cx: &mut JSContext, index: u32, item: DOMString) -> Fallible<()> {
        self.ReplaceItem(cx, item, index).map(|_| ())
    }
    fn InsertItemBefore(
        &self,
        cx: &mut JSContext,
        item: DOMString,
        index: u32,
    ) -> Fallible<DOMString> {
        let mut values = self.read(<[String]>::to_vec);
        values.insert((index as usize).min(values.len()), item.to_string());
        self.write(cx, values)?;
        Ok(item)
    }
    fn AppendItem(&self, cx: &mut JSContext, item: DOMString) -> Fallible<DOMString> {
        self.InsertItemBefore(cx, item, self.Length())
    }
    fn ReplaceItem(&self, cx: &mut JSContext, item: DOMString, index: u32) -> Fallible<DOMString> {
        let mut values = self.read(<[String]>::to_vec);
        *values
            .get_mut(index as usize)
            .ok_or(Error::IndexSize(None))? = item.to_string();
        self.write(cx, values)?;
        Ok(item)
    }
    fn RemoveItem(&self, cx: &mut JSContext, index: u32) -> Fallible<DOMString> {
        let item = self.GetItem(index)?;
        let mut values = self.read(<[String]>::to_vec);
        values.remove(index as usize);
        self.write(cx, values)?;
        Ok(item)
    }
}
