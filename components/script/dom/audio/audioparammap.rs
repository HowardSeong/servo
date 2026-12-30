/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::audioparam::AudioParam;
use crate::dom::bindings::codegen::Bindings::AudioParamMapBinding::AudioParamMapMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::window::Window;
use dom_struct::dom_struct;
use indexmap::IndexMap;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::like::Maplike;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct AudioParamMap {
    reflector: Reflector,
    #[custom_trace]
    entries: DomRefCell<IndexMap<DOMString, Dom<AudioParam>>>,
}

impl Maplike for AudioParamMap {
    type Key = DOMString;
    type Value = DomRoot<AudioParam>;
    fn get_index(&self, _: &mut JSContext, index: u32) -> Option<(Self::Key, Self::Value)> {
        self.entries
            .borrow()
            .get_index(index as usize)
            .map(|(key, param)| (key.clone(), DomRoot::from_ref(&**param)))
    }
    fn size(&self, _: &mut JSContext) -> u32 {
        self.Size()
    }
    fn get(&self, _: &mut JSContext, key: Self::Key) -> Option<Self::Value> {
        self.entries
            .borrow()
            .get(&key)
            .map(|param| DomRoot::from_ref(&**param))
    }
    fn has(&self, _: &mut JSContext, key: Self::Key) -> bool {
        self.entries.borrow().contains_key(&key)
    }
    fn set(&self, _: &mut JSContext, key: Self::Key, value: Self::Value) {
        self.insert(key, &value)
    }
    fn clear(&self, _: &mut JSContext) {
        self.entries.borrow_mut().clear()
    }
    fn delete(&self, _: &mut JSContext, key: Self::Key) -> bool {
        self.entries.borrow_mut().shift_remove(&key).is_some()
    }
}

impl AudioParamMap {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                entries: Default::default(),
            }),
            window,
        )
    }
    pub(crate) fn insert(&self, name: DOMString, param: &AudioParam) {
        self.entries.borrow_mut().insert(name, Dom::from_ref(param));
    }
}
impl AudioParamMapMethods<crate::DomTypeHolder> for AudioParamMap {
    fn Size(&self) -> u32 {
        self.entries.borrow().len() as u32
    }
}
