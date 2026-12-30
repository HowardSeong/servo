/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSTransformComponentBinding::CSSTransformComponentMethods;
use crate::dom::bindings::codegen::Bindings::CSSTransformValueBinding::CSSTransformValueMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::types::{CSSStyleValue, CSSTransformComponent, DOMMatrix, Window};
use dom_struct::dom_struct;
use euclid::default::Transform3D;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};

#[dom_struct]
pub(crate) struct CSSTransformValue {
    style: CSSStyleValue,
    components: DomRefCell<Vec<Dom<CSSTransformComponent>>>,
}
impl CSSTransformValue {
    pub(super) fn serialize(&self) -> String {
        self.components
            .borrow()
            .iter()
            .map(|c| c.serialize())
            .collect::<Vec<_>>()
            .join(" ")
    }
}
impl CSSTransformValueMethods<crate::DomTypeHolder> for CSSTransformValue {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        transforms: Vec<DomRoot<CSSTransformComponent>>,
    ) -> Fallible<DomRoot<Self>> {
        if transforms.is_empty() {
            return Err(Error::Type(c"Empty transform list".to_owned()));
        }
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                style: CSSStyleValue::new_inherited(String::new()),
                components: DomRefCell::new(
                    transforms.iter().map(|c| Dom::from_ref(&**c)).collect(),
                ),
            }),
            window,
            proto,
        ))
    }
    fn Is2D(&self) -> bool {
        self.components.borrow().iter().all(|c| c.Is2D())
    }
    fn Length(&self) -> u32 {
        self.components.borrow().len() as u32
    }
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<CSSTransformComponent>> {
        self.components
            .borrow()
            .get(index as usize)
            .map(Dom::as_rooted)
    }
    fn IndexedSetter(&self, index: u32, value: &CSSTransformComponent) -> ErrorResult {
        let mut items = self.components.borrow_mut();
        if index as usize == items.len() {
            items.push(Dom::from_ref(value));
        } else if let Some(item) = items.get_mut(index as usize) {
            *item = Dom::from_ref(value);
        } else {
            return Err(Error::Range(c"Transform index out of range".to_owned()));
        }
        Ok(())
    }
    fn ToMatrix(&self, cx: &mut JSContext) -> Fallible<DomRoot<DOMMatrix>> {
        let mut result = Transform3D::identity();
        for component in self.components.borrow().iter() {
            result = component.transform(cx)?.then(&result);
        }
        Ok(DOMMatrix::new(cx, &self.global(), self.Is2D(), result))
    }
}
