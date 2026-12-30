/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::mp4_init::{AppendWindow, FragmentIndex};
use super::webm_index::WebmIndex;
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
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::mediasource::MediaSource;
use crate::dom::timeranges::{TimeRanges, TimeRangesContainer};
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
    #[no_trace]
    index: DomRefCell<FragmentIndex>,
    #[no_trace]
    webm: DomRefCell<WebmIndex>,
    init_bytes: DomRefCell<Vec<u8>>,
    cached_ranges: MutNullableDom<TimeRanges>,
    #[no_trace]
    metadata: DomRefCell<Option<servo_media::player::metadata::Metadata>>,
    detached: Cell<bool>,
    updating: Cell<bool>,
    generation: Cell<u64>,
    sequence: Cell<bool>,
    group_start: Cell<Option<f64>>,
    offset: Cell<f64>,
    start: Cell<f64>,
    end: Cell<f64>,
}
fn generates_timestamps(kind: &str) -> bool {
    let mime = kind.split(';').next().unwrap_or_default().trim();
    mime.eq_ignore_ascii_case("audio/mpeg") || mime.eq_ignore_ascii_case("audio/aac")
}

impl SourceBuffer {
    pub(crate) fn new(cx: &mut JSContext, source: &MediaSource, kind: String) -> DomRoot<Self> {
        let sequence = generates_timestamps(&kind);
        reflect_dom_object(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                source: Dom::from_ref(source),
                kind: DomRefCell::new(kind),
                index: Default::default(),
                webm: Default::default(),
                init_bytes: Default::default(),
                cached_ranges: Default::default(),
                metadata: Default::default(),
                detached: Cell::new(false),
                updating: Cell::new(false),
                generation: Cell::new(0),
                sequence: Cell::new(sequence),
                group_start: Cell::new(None),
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
    fn is_webm_video(&self) -> bool {
        self.kind
            .borrow()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("video/webm")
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

    fn untrimmed_limits(&self) -> (f64, f64) {
        if self.is_webm_video() {
            self.webm.borrow().limits()
        } else {
            self.index.borrow().duration_limits()
        }
    }

    pub(crate) fn duration_limits(&self) -> (f64, f64) {
        let (latest, end) = self.untrimmed_limits();
        match self.source.cutoff() {
            Some(cutoff) => (latest.min(cutoff), end.min(cutoff)),
            None => (latest, end),
        }
    }

    pub(crate) fn ranges(&self) -> Option<TimeRangesContainer> {
        let ranges = if self.is_webm_video() {
            self.webm.borrow().buffered()?
        } else {
            self.index.borrow().buffered(self.source.ended())?
        };
        let Some(cutoff) = self.source.cutoff() else {
            return Some(ranges);
        };
        let mut trimmed = TimeRangesContainer::default();
        for i in 0..ranges.len() {
            let start = ranges.start(i).ok()?;
            let end = ranges.end(i).ok()?.min(cutoff);
            if end > start {
                let _ = trimmed.add(start, end);
            }
        }
        Some(trimmed)
    }

    pub(crate) fn metadata(&self) -> Option<servo_media::player::metadata::Metadata> {
        self.metadata.borrow().clone()
    }

    pub(crate) fn invalidate_ranges(&self) {
        self.cached_ranges.set(None);
    }

    fn append(&self, cx: &mut JSContext, bytes: Vec<u8>) -> bool {
        let (bytes, metadata) = if self.is_mp4() {
            let mut window = AppendWindow {
                sequence: self.sequence.get(),
                group_start: self.group_start.get(),
                offset: self.offset.get(),
                start: self.start.get(),
                end: self.end.get(),
            };
            let parsed = self.index.borrow_mut().append(bytes, &mut window);
            let Some(parsed) = parsed else {
                self.index.borrow_mut().reset_parser();
                return false;
            };
            self.group_start.set(window.group_start);
            self.offset.set(window.offset);
            parsed
        } else {
            if self.is_webm_video() {
                let unmodified = !self.sequence.get() && self.offset.get() == 0. &&
                    self.start.get() == 0. && self.end.get() == f64::INFINITY;
                self.webm.borrow_mut().append(&bytes, unmodified);
            }
            (bytes, None)
        };
        if bytes.is_empty() {
            return true;
        }
        // Keep an incomplete initialization segment out of the decoder:
        // abort() must be able to discard the partial box without replaying it.
        let bytes = if self.is_mp4() {
            let mut init = self.init_bytes.borrow_mut();
            if !self.index.borrow().initialized()
                && init.len().saturating_add(bytes.len()) <= 4 * 1024 * 1024
            {
                init.extend(bytes);
                return true;
            }
            if init.is_empty() {
                bytes
            } else {
                init.extend(bytes);
                std::mem::take(&mut *init)
            }
        } else {
            bytes
        };
        if self.source.append(self, bytes).is_err() {
            return false;
        }
        self.source.activate(self);
        if let Some(metadata) = metadata {
            *self.metadata.borrow_mut() = Some(metadata);
            self.source.update_metadata(cx);
        }
        if let Ok(element) = self.source.element() {
            let (_, end) = self.untrimmed_limits();
            self.source.extend_duration(end);
            element.resume_buffered_seek();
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
                buffer.target.fire_event(cx, Atom::from("updatestart"));
                if generation != buffer.generation.get() {
                    return;
                }
                buffer.invalidate_ranges();
                if let Some(end) = trim {
                    buffer.source.trim(end);
                }
                let success = payload.is_none_or(|bytes| bytes.is_empty() || buffer.append(cx, bytes));
                if generation != buffer.generation.get() {
                    return;
                }
                buffer.updating.set(false);
                let completed = Trusted::new(&*buffer);
                buffer.global().task_manager().media_element_task_source()
                    .queue(task!(source_buffer_complete: move |cx| {
                        let buffer = completed.root();
                        buffer.target.fire_event(cx, Atom::from(if success { "update" } else { "error" }));
                        buffer.target.fire_event(cx, Atom::from("updateend"));
                    }));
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
        if self.detached.get() || self.updating.get() {
            return Err(Error::InvalidState(None));
        }
        self.source.resume_appending()?;
        if value == AppendMode::Segments && generates_timestamps(&self.kind.borrow()) {
            return Err(Error::Type(
                c"Generated timestamps require sequence mode".to_owned(),
            ));
        }
        self.group_start
            .set((value == AppendMode::Sequence).then(|| self.duration_limits().1));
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
        if let Some(ranges) = self.cached_ranges.get() {
            return Ok(ranges);
        }
        let ranges = if let Some(indexed) = self.ranges() {
            TimeRanges::new(cx, self.global().as_window(), indexed)
        } else {
            self.source.element()?.Buffered(cx)
        };
        self.cached_ranges.set(Some(&ranges));
        Ok(ranges)
    }
    fn TimestampOffset(&self) -> Finite<f64> {
        Finite::new(self.offset.get()).unwrap()
    }
    fn SetTimestampOffset(&self, value: Finite<f64>) -> Fallible<()> {
        if self.detached.get() || self.updating.get() {
            return Err(Error::InvalidState(None));
        }
        self.source.resume_appending()?;
        self.group_start.set(self.sequence.get().then_some(*value));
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
        if self.detached.get() || self.updating.get() || self.source.element()?.GetError().is_some()
        {
            return Err(Error::InvalidState(None));
        }
        self.source.resume_appending()?;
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
        self.index.borrow_mut().reset_parser();
        self.webm.borrow_mut().reset_parser();
        self.init_bytes.borrow_mut().clear();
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
