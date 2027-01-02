/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, local_name, ns};
use js::context::{JSContext, NoGC};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::HTMLAllCollectionBinding::HTMLAllCollectionMethods;
use crate::dom::bindings::codegen::Bindings::HTMLCollectionBinding::HTMLCollectionMethods;
use crate::dom::bindings::codegen::UnionTypes::HTMLCollectionOrElement;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::html::htmlcollection::{CollectionFilter, HTMLCollection};
use crate::dom::node::{Node, NodeTraits};
use crate::dom::window::Window;

/// The value of `document.all`.
/// <https://html.spec.whatwg.org/multipage/#the-htmlallcollection-interface>
#[dom_struct]
pub(crate) struct HTMLAllCollection {
    reflector_: Reflector,
    root: Dom<Node>,
    elements: Dom<HTMLCollection>,
}

/// <https://html.spec.whatwg.org/multipage/#all-named-elements>
fn named_by_name(element: &Element) -> bool {
    element.namespace() == &ns!(html) &&
        matches!(
            *element.local_name(),
            local_name!("a") |
                local_name!("button") |
                local_name!("embed") |
                local_name!("form") |
                local_name!("frame") |
                local_name!("frameset") |
                local_name!("iframe") |
                local_name!("img") |
                local_name!("input") |
                local_name!("map") |
                local_name!("meta") |
                local_name!("object") |
                local_name!("select") |
                local_name!("textarea")
        )
}

#[derive(JSTraceable, MallocSizeOf)]
struct NameFilter {
    #[no_trace]
    name: Atom,
}

impl CollectionFilter for NameFilter {
    fn filter<'a>(&self, element: &'a Element, _: &'a Node) -> bool {
        element.get_id().is_some_and(|id| id == self.name) ||
            (named_by_name(element) && element.get_name().is_some_and(|name| name == self.name))
    }
}

/// An array index property name, without signs, leading zeros and the largest value.
fn array_index(name: &str) -> Option<u32> {
    let is_canonical = name == "0" ||
        (!name.starts_with('0') && name.bytes().all(|byte| byte.is_ascii_digit()));
    name.parse()
        .ok()
        .filter(|index| is_canonical && *index != u32::MAX)
}

impl HTMLAllCollection {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        document: &Document,
    ) -> DomRoot<HTMLAllCollection> {
        let root = document.upcast::<Node>();
        let elements =
            HTMLCollection::by_qualified_name(cx, window, root, LocalName::from("*"));
        reflect_dom_object(
            cx,
            Box::new(HTMLAllCollection {
                reflector_: Reflector::new(),
                root: Dom::from_ref(root),
                elements: Dom::from_ref(&*elements),
            }),
            window,
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-get-all-named>
    fn all_named(&self, cx: &mut JSContext, name: DOMString) -> Option<HTMLCollectionOrElement> {
        // Step 1. If name is the empty string, return null.
        if name.is_empty() {
            return None;
        }
        // Step 2. Let subCollection be an HTMLCollection object rooted at the same Document as
        // collection, whose filter matches only elements that are either: …
        let filter = NameFilter {
            name: Atom::from(name),
        };
        {
            let mut named = self
                .elements
                .elements_iter(cx.no_gc())
                .filter(|element| filter.filter(element, &self.root));
            // Step 4. Otherwise, if subCollection is empty, return null.
            let first = named.next()?;
            // Step 3. If there is exactly one element in subCollection, then return that element.
            if named.next().is_none() {
                return Some(HTMLCollectionOrElement::Element(first.as_rooted()));
            }
        }
        // Step 5. Otherwise, return subCollection.
        let window = self.root.owner_window();
        Some(HTMLCollectionOrElement::HTMLCollection(
            HTMLCollection::new(cx, &window, &self.root, Box::new(filter)),
        ))
    }
}

impl HTMLAllCollectionMethods<crate::DomTypeHolder> for HTMLAllCollection {
    /// <https://html.spec.whatwg.org/multipage/#dom-htmlallcollection-length>
    fn Length(&self, cx: &JSContext) -> u32 {
        self.elements.Length(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#the-htmlallcollection-interface:supported-property-indices>
    fn IndexedGetter(&self, cx: &JSContext, index: u32) -> Option<DomRoot<Element>> {
        self.elements.IndexedGetter(cx, index)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-htmlallcollection-nameditem>
    fn NamedItem(&self, cx: &mut JSContext, name: DOMString) -> Option<HTMLCollectionOrElement> {
        self.all_named(cx, name)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-htmlallcollection-nameditem>
    fn NamedGetter(&self, cx: &mut JSContext, name: DOMString) -> Option<HTMLCollectionOrElement> {
        self.all_named(cx, name)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-htmlallcollection-item>
    fn Item(
        &self,
        cx: &mut JSContext,
        name_or_index: Option<DOMString>,
    ) -> Option<HTMLCollectionOrElement> {
        // Step 1. If nameOrIndex was not provided, return null.
        let name_or_index = name_or_index?;
        // Step 2. Return the result of getting the "all"-indexed or named element(s) from this,
        // given nameOrIndex.
        let index = array_index(&name_or_index.str());
        match index {
            Some(index) => self
                .elements
                .Item(cx, index)
                .map(HTMLCollectionOrElement::Element),
            None => self.all_named(cx, name_or_index),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#the-htmlallcollection-interface:supported-property-names>
    fn SupportedPropertyNames(&self, no_gc: &NoGC) -> Vec<DOMString> {
        let mut names: Vec<Atom> = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        for element in self.elements.elements_iter(no_gc) {
            let name = element.get_name().filter(|_| named_by_name(&element));
            for name in element.get_id().into_iter().chain(name) {
                if !name.is_empty() && seen.insert(name.clone()) {
                    names.push(name);
                }
            }
        }
        names
            .into_iter()
            .map(|name| DOMString::from(&*name))
            .collect()
    }
}
