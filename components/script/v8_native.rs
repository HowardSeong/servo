// Test-only, synchronous bridge to a fixed V8 workload. No JS source crosses the ABI.
use std::ffi::c_void;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLElementBinding::HTMLElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::UnionTypes::StringOrElementCreationOptions;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::node::Node;
use js::context::JSContext;

struct Host<'a> {
    cx: &'a mut JSContext,
    document: &'a Document,
    elements: Vec<DomRoot<Element>>,
}

impl Host<'_> {
    fn dispatch(&mut self, op: i32, a: i32, b: i32, text: &str) -> Option<i32> {
        let element = self.elements.get(a as usize)?;
        let node = element.upcast::<Node>();
        Some(match op {
            1 if text == "div" && self.elements.len() < 64 => {
                let options = StringOrElementCreationOptions::String(DOMString::new());
                let child = self
                    .document
                    .CreateElement(self.cx, text.into(), options)
                    .ok()?;
                let id = self.elements.len() as i32;
                self.elements.push(child);
                id
            },
            2 | 7 => {
                let child = self.elements.get(b as usize)?.upcast::<Node>();
                let result = if op == 2 {
                    node.AppendChild(self.cx, child)
                } else {
                    node.RemoveChild(self.cx, child)
                };
                match result {
                    Ok(value) if std::ptr::eq(&*value, child) => b,
                    Err(Error::HierarchyRequest(_)) => -2,
                    Err(Error::NotFound(_)) => -3,
                    _ => -1,
                }
            },
            3 => {
                element.SetId(self.cx, text.into());
                1
            },
            4 => i32::from(
                self.document
                    .GetElementById(self.cx, text.into())
                    .is_some_and(|found| std::ptr::eq(&*found, &**element)),
            ),
            5 => {
                node.SetTextContent(self.cx, Some(text.into())).ok()?;
                1
            },
            6 => element.downcast::<HTMLElement>()?.OffsetHeight(self.cx),
            8 => i32::from(node.GetTextContent()? == DOMString::from(text)),
            9 => {
                element.downcast::<HTMLElement>()?.Click(self.cx);
                1
            },
            _ => return None,
        })
    }
}

#[allow(unsafe_code)]
#[link(name = "rook_v8_native")]
unsafe extern "C" {
    fn rook_v8_fixture_v1(
        host: *mut c_void,
        call: unsafe extern "C" fn(*mut c_void, i32, i32, i32, *const u8, usize) -> i32,
        out: *mut u8,
        capacity: usize,
    ) -> usize;
}

#[allow(unsafe_code)]
unsafe extern "C" fn invoke(
    host: *mut c_void,
    op: i32,
    a: i32,
    b: i32,
    bytes: *const u8,
    len: usize,
) -> i32 {
    // The fixture calls synchronously on this script thread. It cannot retain
    // host or dispatch into this V8 isolate from a page event handler.
    let host = unsafe { &mut *host.cast::<Host<'_>>() };
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return -1;
    };
    host.dispatch(op, a, b, text).unwrap_or(-1)
}

#[allow(unsafe_code)]
pub(crate) fn run(cx: &mut JSContext, document: &Document) -> String {
    let url = document.url();
    if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") {
        return "unexpected origin".into();
    }
    let Some(body) = document.GetBody() else {
        return "missing body".into();
    };
    let mut host = Host {
        cx,
        document,
        elements: vec![DomRoot::upcast::<Element>(body)],
    };
    let mut output = [0u8; 4096];
    // The library drops the isolate before returning and writes at most capacity bytes.
    let count = unsafe {
        rook_v8_fixture_v1(
            std::ptr::from_mut(&mut host).cast(),
            invoke,
            output.as_mut_ptr(),
            output.len(),
        )
    };
    if count == 0 || count > output.len() {
        return "V8 fixture failed".into();
    }
    String::from_utf8_lossy(&output[..count]).into_owned()
}
