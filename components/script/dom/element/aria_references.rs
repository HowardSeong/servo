/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::*;
use crate::dom::bindings::utils::to_frozen_array;
use crate::dom::raredata::ReflectedList;
use js::conversions::{ConversionResult, FromJSValConvertible};

impl Element {
    pub(super) fn can_reference_element(&self, no_gc: &NoGC, target: &Element) -> bool {
        self.upcast::<Node>()
            .inclusive_ancestors(ShadowIncluding::Yes)
            .skip(1)
            .any(|ancestor| ancestor.is_ancestor_of(no_gc, target.upcast()))
    }

    pub(super) fn reference_by_id(&self, cx: &JSContext, id: &str) -> Option<DomRoot<Element>> {
        if id.is_empty() {
            return None;
        }
        let node = self.upcast::<Node>();
        let id = Atom::from(id);
        let no_gc = cx.no_gc();
        if node.is_in_a_document_tree() {
            return node.owner_doc_unrooted(no_gc).get_element_by_id(no_gc, &id);
        }
        if let Some(shadow) = node.containing_shadow_root() {
            return shadow
                .upcast::<DocumentFragment>()
                .id_map()
                .get(no_gc, shadow.upcast(), &id);
        }
        // Detached subtrees and ordinary document fragments have no live ID index.
        let root = node.GetRootNode(&GetRootNodeOptions::empty());
        root.traverse_preorder_unrooted(cx.no_gc(), ShadowIncluding::No)
            .find_map(|node| {
                let element = UnrootedDom::downcast::<Element>(node)?;
                (element.get_id().as_ref() == Some(&id)).then(|| element.as_rooted())
            })
    }

    /// <https://html.spec.whatwg.org/multipage/common-dom-interfaces.html#attr-associated-elements>
    fn associated_elements(
        &self,
        cx: &JSContext,
        attr: &LocalName,
    ) -> Option<Vec<DomRoot<Element>>> {
        if let Some(targets) = self
            .rare_data()
            .as_ref()
            .and_then(|data| data.explicit_element_lists.get(attr))
        {
            return Some(
                targets
                    .iter()
                    .filter_map(WeakRef::root)
                    .filter(|target| self.can_reference_element(cx.no_gc(), target))
                    .collect(),
            );
        }
        Some(
            self.get_attribute_string_ref(attr)?
                .value()
                .as_ref()
                .split_ascii_whitespace()
                .filter_map(|id| self.reference_by_id(cx, id))
                .collect(),
        )
    }

    pub(super) fn get_reflected_list(
        &self,
        cx: &mut JSContext,
        attr: &LocalName,
        mut out: js::rust::MutableHandleValue,
    ) {
        let Some(elements) = self.associated_elements(cx, attr) else {
            if let Some(data) = self.rare_data_mut().as_mut() {
                data.reflected_element_lists.remove(attr);
            }
            out.set(js::jsval::NullValue());
            return;
        };
        if let Some(old) = self
            .rare_data()
            .as_ref()
            .and_then(|data| data.reflected_element_lists.get(attr))
            && old.matches_targets(&elements)
        {
            out.set(old.array.get());
            return;
        }
        let entry = ReflectedList::freeze(cx, &elements, out.reborrow());
        self.ensure_rare_data(cx.no_gc())
            .reflected_element_lists
            .insert(attr.clone(), entry);
    }

    pub(super) fn set_reflected_list(
        &self,
        cx: &mut JSContext,
        attr: &LocalName,
        value: js::gc::HandleValue,
    ) -> Fallible<()> {
        if value.is_null_or_undefined() {
            self.remove_attribute(cx, &ns!(), attr);
            return Ok(());
        }
        let elements = ReflectedList::convert(cx, value)?;
        self.set_string_attribute(cx, attr, DOMString::new());
        let targets = elements
            .iter()
            .map(|element| WeakRef::new(&**element))
            .collect();
        self.ensure_rare_data(cx.no_gc())
            .explicit_element_lists
            .insert(attr.clone(), targets);
        Ok(())
    }
}

impl ReflectedList {
    pub(crate) fn convert(
        cx: &mut JSContext,
        value: js::gc::HandleValue,
    ) -> Fallible<Vec<DomRoot<Element>>> {
        let ConversionResult::Success(elements) =
            Vec::<DomRoot<Element>>::from_jsval(cx, value, ()).map_err(|_| Error::JSFailed)?
        else {
            return Err(Error::Type(c"Expected an iterable of elements".to_owned()));
        };
        Ok(elements)
    }

    pub(crate) fn matches_targets(&self, elements: &[DomRoot<Element>]) -> bool {
        self.targets.len() == elements.len()
            && self
                .targets
                .iter()
                .zip(elements)
                .all(|(target, current)| target.root().as_ref() == Some(current))
    }

    pub(crate) fn freeze(
        cx: &mut JSContext,
        elements: &[DomRoot<Element>],
        mut out: js::rust::MutableHandleValue,
    ) -> Box<Self> {
        to_frozen_array(cx, elements, out.reborrow());
        Box::new(Self {
            targets: elements
                .iter()
                .map(|target| WeakRef::new(&**target))
                .collect(),
            array: Heap::boxed(out.get()),
        })
    }
}
