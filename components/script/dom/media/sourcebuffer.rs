/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::buffer_source::get_buffer_source_copy;
use crate::dom::bindings::codegen::Bindings::HTMLMediaElementBinding::HTMLMediaElementMethods;
use crate::dom::bindings::codegen::Bindings::SourceBufferBinding::{
    AppendMode, SourceBufferMethods,
};
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferViewOrArrayBuffer;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::mediasource::MediaSource;
use crate::dom::timeranges::TimeRanges;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use std::cell::Cell;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct SourceBuffer {
    target: EventTarget,
    source: Dom<MediaSource>,
    kind: DomRefCell<String>,
    init: DomRefCell<Option<Vec<u8>>>,
    detached: Cell<bool>,
    updating: Cell<bool>,
    generation: Cell<u64>,
    sequence: Cell<bool>,
    offset: Cell<f64>,
    start: Cell<f64>,
    end: Cell<f64>,
}
impl SourceBuffer {
    pub(crate) fn new(cx: &mut JSContext, source: &MediaSource, kind: String) -> DomRoot<Self> {
        let sequence = kind.eq_ignore_ascii_case("audio/mpeg");
        reflect_dom_object(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                source: Dom::from_ref(source),
                kind: DomRefCell::new(kind),
                init: DomRefCell::new(Some(Vec::new())),
                detached: Cell::new(false),
                updating: Cell::new(false),
                generation: Cell::new(0),
                sequence: Cell::new(sequence),
                offset: Cell::new(0.),
                start: Cell::new(0.),
                end: Cell::new(f64::INFINITY),
            }),
            &*source.global(),
        )
    }
    pub(crate) fn is_audio(&self) -> bool {
        self.kind
            .borrow()
            .trim()
            .to_ascii_lowercase()
            .starts_with("audio/")
    }
    pub(crate) fn is_mp4(&self) -> bool {
        self.kind
            .borrow()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .ends_with("/mp4")
    }
    pub(crate) fn detach(&self) {
        self.cancel();
        self.detached.set(true);
    }
    fn check(&self) -> Fallible<()> {
        if self.detached.get() || self.updating.get() {
            return Err(Error::InvalidState(None));
        }
        self.source.open()
    }
    fn cancel(&self) {
        if self.updating.replace(false) {
            self.generation.set(self.generation.get().wrapping_add(1));
            let target = Trusted::new(self);
            self.global()
                .task_manager()
                .media_element_task_source()
                .queue(task!(source_buffer_cancel: move |cx| {
                    let buffer = target.root();
                    buffer.target.fire_event(cx, Atom::from("abort"));
                    buffer.target.fire_event(cx, Atom::from("updateend"));
                }));
        }
    }

    fn append(&self, cx: &mut JSContext, bytes: Vec<u8>) -> bool {
        let mut metadata = None;
        if self.is_mp4() && self.source.single_buffer() {
            let mut init = self.init.borrow_mut();
            if let Some(data) = init.as_mut() {
                const LIMIT: usize = 4 * 1024 * 1024;
                data.extend_from_slice(&bytes[..bytes.len().min(LIMIT - data.len())]);
                metadata = super::mp4_init::metadata(data);
                if metadata.is_some() || data.len() == LIMIT {
                    *init = None;
                }
            }
        }
        if self.source.append(self, bytes).is_err() {
            return false;
        }
        self.source.activate(self);
        if let Some(metadata) = metadata
            && let Ok(element) = self.source.element()
        {
            element.playback_metadata_updated(cx, &metadata);
        }
        true
    }

    fn update(&self, payload: Option<Vec<u8>>, trim: Option<f64>) {
        self.updating.set(true);
        let generation = self.generation.get();
        let target = Trusted::new(self);
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(source_buffer_update: move |cx| {
                let buffer = target.root();
                if generation != buffer.generation.get() {
                    return;
                }
                buffer.target.fire_event(cx, Atom::from("updatestart"));
                if generation != buffer.generation.get() {
                    return;
                }
                if let Some(end) = trim {
                    buffer.source.trim(end);
                }
                let success = payload.is_none_or(|bytes| bytes.is_empty() || buffer.append(cx, bytes));
                if generation != buffer.generation.get() {
                    return;
                }
                buffer.updating.set(false);
                buffer.target.fire_event(cx, Atom::from(if success { "update" } else { "error" }));
                buffer.target.fire_event(cx, Atom::from("updateend"));
            }));
    }
}
impl SourceBufferMethods<crate::DomTypeHolder> for SourceBuffer {
    fn Mode(&self) -> AppendMode {
        if self.sequence.get() {
            AppendMode::Sequence
        } else {
            AppendMode::Segments
        }
    }
    fn SetMode(&self, value: AppendMode) -> Fallible<()> {
        self.check()?;
        if value == AppendMode::Segments && self.kind.borrow().eq_ignore_ascii_case("audio/mpeg") {
            return Err(Error::Type(
                c"Generated timestamps require sequence mode".to_owned(),
            ));
        }
        self.sequence.set(value == AppendMode::Sequence);
        Ok(())
    }
    fn Updating(&self) -> bool {
        self.updating.get()
    }
    fn GetBuffered(&self, cx: &mut JSContext) -> Fallible<DomRoot<TimeRanges>> {
        if self.detached.get() {
            return Err(Error::InvalidState(None));
        }
        Ok(self.source.element()?.Buffered(cx))
    }
    fn TimestampOffset(&self) -> Finite<f64> {
        Finite::new(self.offset.get()).unwrap()
    }
    fn SetTimestampOffset(&self, value: Finite<f64>) -> Fallible<()> {
        self.check()?;
        self.offset.set(*value);
        Ok(())
    }
    fn AppendWindowStart(&self) -> Finite<f64> {
        Finite::new(self.start.get()).unwrap()
    }
    fn SetAppendWindowStart(&self, value: Finite<f64>) -> Fallible<()> {
        self.check()?;
        if *value < 0. || *value >= self.end.get() {
            return Err(Error::Type(c"Invalid start".to_owned()));
        }
        self.start.set(*value);
        Ok(())
    }
    fn AppendWindowEnd(&self) -> f64 {
        self.end.get()
    }
    fn SetAppendWindowEnd(&self, value: f64) -> Fallible<()> {
        self.check()?;
        if value.is_nan() || value <= self.start.get() {
            return Err(Error::Type(c"Invalid end".to_owned()));
        }
        self.end.set(value);
        Ok(())
    }
    fn AppendBuffer(&self, data: ArrayBufferViewOrArrayBuffer) -> Fallible<()> {
        self.check()?;
        let bytes = get_buffer_source_copy((&data).into());
        if bytes
            .len()
            .saturating_add(self.source.element()?.media_segment_bytes())
            > 64 * 1024 * 1024
        {
            return Err(Error::QuotaExceeded {
                quota: None,
                requested: None,
            });
        }
        self.update(Some(bytes), None);
        Ok(())
    }
    fn Abort(&self) -> Fallible<()> {
        if self.detached.get() {
            return Err(Error::InvalidState(None));
        }
        self.source.open()?;
        self.cancel();
        self.start.set(0.);
        self.end.set(f64::INFINITY);
        Ok(())
    }
    fn ChangeType(&self, kind: DOMString) -> Fallible<()> {
        if kind.is_empty() {
            return Err(Error::Type(c"Empty content type".to_owned()));
        }
        self.check()?;
        if !MediaSource::supported(&kind.to_string()) {
            return Err(Error::NotSupported(None));
        }
        *self.kind.borrow_mut() = kind.to_string();
        Ok(())
    }
    fn Remove(&self, start: Finite<f64>, end: f64) -> Fallible<()> {
        use crate::dom::bindings::codegen::Bindings::MediaSourceBinding::MediaSourceMethods;
        self.check()?;
        let duration = self.source.Duration();
        if duration.is_nan() || *start < 0. || *start > duration || end.is_nan() || end <= *start {
            return Err(Error::Type(c"Invalid removal range".to_owned()));
        }
        if self.source.element()?.media_segment_bytes() != 0
            || self.source.ActiveSourceBuffers().first().is_some()
        {
            if !self.source.single_buffer() || end < duration {
                return Err(Error::NotSupported(None));
            }
            self.update(None, Some(*start));
        } else {
            self.update(None, None);
        }
        Ok(())
    }
    event_handler!(updatestart, GetOnupdatestart, SetOnupdatestart);
    event_handler!(update, GetOnupdate, SetOnupdate);
    event_handler!(updateend, GetOnupdateend, SetOnupdateend);
    event_handler!(error, GetOnerror, SetOnerror);
    event_handler!(abort, GetOnabort, SetOnabort);
}
