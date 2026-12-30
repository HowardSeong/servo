/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SourceBufferListBinding::SourceBufferListMethods;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::eventtarget::EventTarget;
use crate::dom::sourcebuffer::SourceBuffer;
use crate::dom::window::Window;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct SourceBufferList {
    target: EventTarget,
    buffers: DomRefCell<Vec<Dom<SourceBuffer>>>,
}
impl SourceBufferList {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                buffers: Default::default(),
            }),
            window.as_global_scope(),
        )
    }
    pub(crate) fn items(&self) -> Vec<DomRoot<SourceBuffer>> {
        self.buffers
            .borrow()
            .iter()
            .map(|b| DomRoot::from_ref(&**b))
            .collect()
    }
    pub(crate) fn contains(&self, buffer: &SourceBuffer) -> bool {
        self.buffers.borrow().iter().any(|b| &**b == buffer)
    }
    pub(crate) fn remove(&self, buffer: &SourceBuffer) {
        if self.contains(buffer) {
            self.buffers.borrow_mut().retain(|b| &**b != buffer);
            self.notify("removesourcebuffer");
        }
    }
    pub(crate) fn first(&self) -> Option<DomRoot<SourceBuffer>> {
        self.IndexedGetter(0)
    }
    pub(crate) fn add(&self, buffer: &SourceBuffer) {
        self.buffers.borrow_mut().push(Dom::from_ref(buffer));
        self.notify("addsourcebuffer");
    }
    pub(crate) fn clear(&self) {
        if !self.buffers.borrow().is_empty() {
            self.buffers.borrow_mut().clear();
            self.notify("removesourcebuffer");
        }
    }
    fn notify(&self, name: &'static str) {
        let target = Trusted::new(self);
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(source_buffer_list_event: move |cx| {
                target.root().target.fire_event(cx, Atom::from(name));
            }));
    }
}
impl SourceBufferListMethods<crate::DomTypeHolder> for SourceBufferList {
    fn Length(&self) -> u32 {
        self.buffers.borrow().len() as u32
    }
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<SourceBuffer>> {
        self.buffers
            .borrow()
            .get(index as usize)
            .map(|b| DomRoot::from_ref(&**b))
    }
    event_handler!(addsourcebuffer, GetOnaddsourcebuffer, SetOnaddsourcebuffer);
    event_handler!(
        removesourcebuffer,
        GetOnremovesourcebuffer,
        SetOnremovesourcebuffer
    );
}
