/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ViewTransitionBinding::ViewTransitionTypeSetMethods;
use crate::dom::document::Document;
use atomic_refcell::AtomicRefCell;
use dom_struct::dom_struct;
use indexmap::IndexSet;
use js::context::JSContext;
use script_bindings::like::Setlike;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::Dom;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct ViewTransitionTypeSet {
    reflector: Reflector,
    document: Dom<Document>,
    #[no_trace]
    internal: AtomicRefCell<IndexSet<DOMString>>,
}

impl ViewTransitionTypeSet {
    pub(crate) fn new(
        cx: &mut JSContext,
        document: &Document,
        types: Vec<DOMString>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                document: Dom::from_ref(document),
                internal: AtomicRefCell::new(types.into_iter().collect()),
            }),
            document.window(),
        )
    }

    pub(crate) fn update_selectors(&self, cx: &mut JSContext) {
        // A script can retain and mutate a set after its transition has ended.
        if !self
            .document
            .GetActiveViewTransition()
            .is_some_and(|active| std::ptr::eq(active.type_set(), self))
        {
            return;
        }
        let Some(root) = self.document.GetDocumentElement() else {
            return;
        };
        let types = self
            .internal
            .borrow()
            .iter()
            .filter(|name| {
                style::values::CustomIdent::from_ident(&(&*name.str()).into(), &["none"]).is_ok()
                    && !name
                        .str()
                        .get(..4)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("-ua-"))
            })
            .map(|name| Atom::from(&*name.str()))
            .collect();
        root.set_view_transition_types(cx.no_gc(), Some(types));
    }
}

impl Setlike for ViewTransitionTypeSet {
    type Key = DOMString;

    #[inline(always)]
    fn get_index(&self, cx: &mut JSContext, index: u32) -> Option<Self::Key> {
        self.internal.get_index(cx, index)
    }

    #[inline(always)]
    fn size(&self, cx: &mut JSContext) -> u32 {
        self.internal.size(cx)
    }

    #[inline(always)]
    fn add(&self, cx: &mut JSContext, key: Self::Key) {
        self.internal.add(cx, key);
        self.update_selectors(cx);
    }

    #[inline(always)]
    fn has(&self, cx: &mut JSContext, key: Self::Key) -> bool {
        self.internal.has(cx, key)
    }

    #[inline(always)]
    fn clear(&self, cx: &mut JSContext) {
        self.internal.clear(cx);
        self.update_selectors(cx);
    }

    #[inline(always)]
    fn delete(&self, cx: &mut JSContext, key: Self::Key) -> bool {
        let removed = self.internal.delete(cx, key);
        if removed {
            self.update_selectors(cx);
        }
        removed
    }
}

impl ViewTransitionTypeSetMethods<crate::DomTypeHolder> for ViewTransitionTypeSet {
    fn Size(&self) -> u32 {
        self.internal.borrow().len() as u32
    }
}
