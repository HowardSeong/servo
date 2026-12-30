/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::*;

impl ElementInternals {
    pub(super) fn invalidate_accessibility(&self, no_gc: &NoGC) {
        let node = self.target_element.upcast::<Node>();
        let document = node.owner_doc_unrooted(no_gc);
        if node.is_connected() && document.accessibility_active() {
            node.add_pending_accessibility_damage(no_gc, AccessibilityDamage::Node);
            // Unlike mutations of host attributes, internal defaults alone do
            // not invalidate CSS. Schedule delivery of the accessibility change.
            document.window().layout().set_needs_new_display_list();
        }
    }

    pub(super) fn set_aria_default(
        &self,
        cx: &mut JSContext,
        name: LocalName,
        value: Option<DOMString>,
    ) {
        if let Some(value) = value {
            let parsed = if name == local_name!("role") {
                AttrValue::from_serialized_tokenlist(value.into())
            } else {
                AttrValue::String(value.into())
            };
            self.aria_defaults
                .safe_borrow_mut(cx.no_gc())
                .insert(name, parsed);
        } else {
            self.aria_defaults.safe_borrow_mut(cx.no_gc()).remove(&name);
        }
        self.invalidate_accessibility(cx.no_gc());
    }

    #[expect(unsafe_code)]
    pub(crate) fn aria_default_for_layout(&self, name: &LocalName) -> Option<&AttrValue> {
        // Called through LayoutDom while script is suspended.
        unsafe { self.aria_defaults.borrow_for_layout() }.get(name)
    }

    pub(super) fn shares_composed_root(&self, target: &Element) -> bool {
        let composed = GetRootNodeOptions { composed: true };
        self.target_element.upcast::<Node>().GetRootNode(&composed)
            == target.upcast::<Node>().GetRootNode(&composed)
    }

    pub(super) fn get_relationship(
        &self,
        cx: &mut JSContext,
        name: &LocalName,
        mut out: js::rust::MutableHandleValue,
    ) {
        let targets = self.relationships.borrow().get(name).map(|targets| {
            targets
                .iter()
                .filter_map(WeakRef::root)
                .filter(|target| self.shares_composed_root(target))
                .collect::<Vec<_>>()
        });
        let Some(targets) = targets else {
            self.reflected_lists
                .safe_borrow_mut(cx.no_gc())
                .remove(name);
            out.set(js::jsval::NullValue());
            return;
        };
        if let Some(previous) = self.reflected_lists.borrow().get(name)
            && previous.matches_targets(&targets)
        {
            out.set(previous.array.get());
            return;
        }
        let frozen = ReflectedList::freeze(cx, &targets, out.reborrow());
        self.reflected_lists
            .safe_borrow_mut(cx.no_gc())
            .insert(name.clone(), frozen);
    }

    pub(super) fn set_relationship(
        &self,
        cx: &mut JSContext,
        name: LocalName,
        value: js::gc::HandleValue,
    ) -> Fallible<()> {
        if value.is_null_or_undefined() {
            self.relationships.safe_borrow_mut(cx.no_gc()).remove(&name);
        } else {
            let elements = ReflectedList::convert(cx, value)?;
            let targets = elements
                .iter()
                .map(|target| WeakRef::new(&**target))
                .collect();
            self.relationships
                .safe_borrow_mut(cx.no_gc())
                .insert(name, targets);
        }
        self.invalidate_accessibility(cx.no_gc());
        Ok(())
    }
}
