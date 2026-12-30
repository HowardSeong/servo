// Test-only, synchronous bridge to a fixed V8 workload. No JS source crosses the ABI.
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::EventListenerBinding::EventListener;
use crate::dom::bindings::codegen::Bindings::EventTargetBinding::AddEventListenerOptions;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::native_raw_obj_fn;
use js::jsapi::CallArgs;
use js::jsval::{JSVal, UndefinedValue};
use script_bindings::conversions::root_from_handlevalue;
use std::cell::Cell;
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

type Notify = unsafe extern "C" fn(*mut c_void, i32, i32, *mut c_void) -> i32;

#[derive(Clone, Copy)]
struct PendingClick {
    data: *mut c_void,
    notify: Notify,
    target: i32,
}

thread_local! {
    static PENDING: Cell<Option<PendingClick>> = const { Cell::new(None) };
}

struct ClearClick;

impl Drop for ClearClick {
    fn drop(&mut self) {
        PENDING.set(None);
    }
}

#[allow(unsafe_code)]
fn target_listener(cx: &mut JSContext, args: CallArgs) -> bool {
    args.rval().set(UndefinedValue());
    let Some(click) = PENDING.take() else {
        return true;
    };
    rooted!(&in(cx) let value = args.get(0).get());
    if let Ok(event) = root_from_handlevalue::<Event>(cx, value.handle())
        && let Some(current) = event.GetCurrentTarget()
        && let Some(element) = current.downcast::<Element>()
        && event
            .GetTarget()
            .as_deref()
            .is_some_and(|target| std::ptr::eq(target, &*current))
    {
        // The V8 call frame lives until Click returns. Consume the callback
        // before invoking it. Borrow the listener's own context, never the
        // suspended outer one. Only the current target may be accessed.
        let document = element.upcast::<Node>().owner_doc();
        let mut nested = Host {
            cx,
            document: &document,
            elements: vec![DomRoot::from_ref(element)],
            event_target: Some(click.target),
            page_event: None,
        };
        let cancel = unsafe {
            (click.notify)(
                click.data,
                event.EventPhase().into(),
                event.DefaultPrevented().into(),
                std::ptr::from_mut(&mut nested).cast(),
            )
        };
        if cancel == 1 {
            event.PreventDefault();
        }
    }
    true
}

struct Host<'a> {
    cx: &'a mut JSContext,
    document: &'a Document,
    elements: Vec<DomRoot<Element>>,
    event_target: Option<i32>,
    page_event: Option<&'a Event>,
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
            12 => {
                let Some(found) = self.document.GetElementById(self.cx, text.into()) else {
                    return Some(-4);
                };
                self.elements
                    .iter()
                    .position(|entry| std::ptr::eq(&**entry, &*found))? as i32
            },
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
#[link(name = "rook_v8_event")]
unsafe extern "C" {
    fn rook_v8_fixture_v2(
        host: *mut c_void,
        call: unsafe extern "C" fn(
            *mut c_void,
            i32,
            i32,
            i32,
            *const u8,
            usize,
            *mut c_void,
            Option<Notify>,
        ) -> i32,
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
    data: *mut c_void,
    notify: Option<Notify>,
) -> i32 {
    // The fixture calls synchronously on this script thread. It cannot retain
    // host. The one-shot V8 listener cannot call this host recursively.
    let host = unsafe { &mut *host.cast::<Host<'_>>() };
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return -1;
    };
    if let Some(target) = host.event_target {
        if a != target || !matches!(op, 5 | 6 | 8) {
            return -1;
        }
        return host.dispatch(op, 0, 0, text).unwrap_or(-1);
    }
    if let Some(event) = host.page_event {
        match op {
            13 => return i32::from(event.IsTrusted()),
            14 => return i32::from(event.EventPhase()),
            15 => return i32::from(event.DefaultPrevented()),
            16 => {
                event.PreventDefault();
                return i32::from(event.DefaultPrevented());
            },
            5 | 6 | 8 | 12 => (),
            _ => return -1,
        }
    }
    if op == 11 {
        let Some(target) = host
            .elements
            .get(a as usize)
            .and_then(|e| e.downcast::<HTMLElement>())
        else {
            return -1;
        };
        let Some(notify) = notify else { return -1 };
        if data.is_null() || PENDING.get().is_some() {
            return -1;
        }
        let fun = native_raw_obj_fn!(host.cx, target_listener, c"rookClick", 1, 0);
        // Root the new function immediately in the current document realm.
        let listener = unsafe { EventListener::new(host.cx, fun) };
        let mut options = AddEventListenerOptions::empty();
        options.once = true;
        options.passive = Some(false);
        let events = target.upcast::<EventTarget>();
        events.add_event_listener("click".into(), Some(listener.clone()), &options);
        PENDING.set(Some(PendingClick {
            data,
            notify,
            target: a,
        }));
        let guard = ClearClick;
        target.Click(host.cx);
        let fired = PENDING.get().is_none();
        drop(guard);
        events.remove_event_listener("click".into(), Some(&listener), &options.parent);
        return i32::from(fired);
    }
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
        event_target: None,
        page_event: None,
    };
    let mut output = [0u8; 4096];
    // The library drops the isolate before returning and writes at most capacity bytes.
    let count = unsafe {
        rook_v8_fixture_v2(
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

// A separate local-page experiment. Keep identifiers, never raw DOM pointers,
// between tasks. Resolve fresh roots for each synchronous entry into V8.
use servo_base::id::PipelineId;
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

static OPENED: AtomicUsize = AtomicUsize::new(0);
static CLOSED: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicUsize = AtomicUsize::new(0);

struct Page {
    key: usize,
    pipeline: PipelineId,
    document: String,
    target: String,
    clicks: usize,
    cancelled: usize,
}

thread_local! {
    static PAGES: RefCell<Vec<Page>> = const { RefCell::new(Vec::new()) };
}

#[allow(unsafe_code)]
unsafe extern "C" {
    fn rook_v8_page_v3(
        key: usize,
        action: i32,
        host: *mut c_void,
        call: unsafe extern "C" fn(
            *mut c_void, i32, i32, i32, *const u8, usize, *mut c_void, Option<Notify>,
        ) -> i32,
        source: *const u8,
        len: usize,
    ) -> i32;
}

#[allow(unsafe_code)]
fn enter_page(key: usize, action: i32, host: Option<&mut Host<'_>>, source: &str) -> i32 {
    // Only the exact local fixture below is admitted. V8 discards access to
    // this stack frame before returning. Destruction has no DOM access.
    unsafe {
        rook_v8_page_v3(
            key, action,
            host.map_or(std::ptr::null_mut(), |h| std::ptr::from_mut(h).cast()),
            invoke, source.as_ptr(), source.len(),
        )
    }
}

pub(crate) fn is_page_script(document: &Document, text: &str) -> bool {
    let url = document.url();
    url.scheme() == "http" && url.host_str() == Some("127.0.0.1") &&
        url.path() == "/v8-page" &&
        url.port().is_some_and(|port| {
            std::env::var("ROOK_V8_PAGE_PORT").ok().and_then(|v| v.parse().ok()) == Some(port)
        }) &&
        text == include_str!("v8_page.js").replace("\r\n", "\n")
}

pub(crate) fn start_page(cx: &mut JSContext, document: &Document, text: &str) {
    let Some(body) = document.GetBody() else { return };
    let pipeline = document.pipeline_id();
    let identity = document.upcast::<Node>().unique_id(pipeline);
    if PAGES.with_borrow(|pages| pages.iter().any(|page| page.pipeline == pipeline)) {
        FAILED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut host = Host {
        cx, document,
        elements: vec![DomRoot::upcast::<Element>(body)],
        event_target: None,
        page_event: None,
    };
    let key = OPENED.fetch_add(1, Ordering::Relaxed) + 1;
    if enter_page(key, 0, Some(&mut host), text) != 1 || host.elements.len() != 2 {
        enter_page(key, 2, None, "");
        FAILED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let target = host.elements[1].upcast::<Node>().unique_id(pipeline);
    PAGES.with_borrow_mut(|pages| pages.push(Page {
        key, pipeline, document: identity, target, clicks: 0, cancelled: 0,
    }));
}

pub(crate) fn page_click(cx: &mut JSContext, event: &Event) {
    if event.EventPhase() != 2 || PAGES.with_borrow(Vec::is_empty) {
        return;
    }
    let Some(current) = event.GetCurrentTarget() else { return };
    let Some(element) = current.downcast::<Element>() else { return };
    if !event.GetTarget().is_some_and(|target| std::ptr::eq(&*target, &*current)) {
        return;
    }
    let node = element.upcast::<Node>();
    let document = node.owner_doc();
    let pipeline = document.pipeline_id();
    let key = PAGES.with_borrow(|pages| pages.iter()
        .find(|p| p.pipeline == pipeline &&
            p.document == document.upcast::<Node>().unique_id(pipeline) &&
            p.target == node.unique_id(pipeline))
        .map(|p| p.key));
    let Some(key) = key else { return };
    let Some(body) = document.GetBody() else { return };
    let mut host = Host {
        cx, document: &document,
        elements: vec![DomRoot::upcast::<Element>(body), DomRoot::from_ref(element)],
        event_target: None,
        page_event: Some(event),
    };
    let status = enter_page(key, 1, Some(&mut host), "");
    if status != 1 + i32::from(event.DefaultPrevented()) {
        FAILED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    PAGES.with_borrow_mut(|pages| {
        if let Some(page) = pages.iter_mut().find(|p| p.key == key) {
            page.clicks += 1;
            page.cancelled += usize::from(event.DefaultPrevented());
        }
    });
}

pub(crate) fn close_page(pipeline: PipelineId) {
    let page = PAGES.with_borrow_mut(|pages| {
        pages.iter().position(|p| p.pipeline == pipeline).map(|i| pages.swap_remove(i))
    });
    if let Some(page) = page {
        if enter_page(page.key, 2, None, "") == 1 {
            CLOSED.fetch_add(1, Ordering::Relaxed);
        } else {
            FAILED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(crate) fn page_stats(document: &Document) -> String {
    PAGES.with_borrow(|pages| {
        let page = pages.iter().find(|p| p.pipeline == document.pipeline_id());
        serde_json::json!({
            "opened": OPENED.load(Ordering::Relaxed),
            "closed": CLOSED.load(Ordering::Relaxed),
            "failed": FAILED.load(Ordering::Relaxed),
            "key": page.map(|p| p.key),
            "clicks": page.map(|p| p.clicks),
            "cancelled": page.map(|p| p.cancelled),
        }).to_string()
    })
}
