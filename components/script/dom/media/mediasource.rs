/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::HTMLMediaElementBinding::HTMLMediaElementMethods;
use crate::dom::bindings::codegen::Bindings::MediaSourceBinding::{
    EndOfStreamError, MediaSourceMethods, ReadyState,
};
use crate::dom::bindings::codegen::Bindings::SourceBufferBinding::SourceBufferMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::html::htmlmediaelement::HTMLMediaElement;
use crate::dom::sourcebuffer::SourceBuffer;
use crate::dom::sourcebufferlist::SourceBufferList;
use crate::dom::timeranges::TimeRangesContainer;
use crate::dom::window::Window;
use crate::event_loop::timers::{OneshotTimerCallback, OneshotTimerHandle};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_media::{ServoMedia, SupportsMediaType};
use std::cell::{Cell, RefCell};
use std::time::Duration;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct MediaSource {
    target: EventTarget,
    element: MutNullableDom<HTMLMediaElement>,
    buffers: Dom<SourceBufferList>,
    active: Dom<SourceBufferList>,
    #[no_trace]
    #[ignore_malloc_size_of = "GStreamer segment muxer"]
    muxer: RefCell<Option<Box<dyn servo_media::streams::SegmentMuxer>>>,
    poll: Cell<Option<OneshotTimerHandle>>,
    ended: Cell<bool>,
    duration: Cell<f64>,
    cutoff: Cell<Option<f64>>,
    live: Cell<Option<(f64, f64)>>,
}
impl MediaSource {
    pub(crate) fn attach(&self, element: &HTMLMediaElement) -> bool {
        if self.element.get().is_some() {
            return false;
        }
        self.element.set(Some(element));
        self.notify("sourceopen");
        true
    }
    pub(crate) fn detach(&self) {
        self.element.set(None);
        self.ended.set(false);
        self.duration.set(f64::NAN);
        self.cutoff.set(None);
        self.live.set(None);
        self.stop_muxer();
        for buffer in self.buffers.items() {
            buffer.detach();
        }
        self.active.clear();
        self.buffers.clear();
        self.notify("sourceclose");
    }
    pub(crate) fn element(&self) -> Fallible<DomRoot<HTMLMediaElement>> {
        self.element.get().ok_or(Error::InvalidState(None))
    }
    // Initialization segments establish the track list even if one track
    // has not supplied media samples for the decoder yet.
    pub(crate) fn update_metadata(&self, cx: &mut JSContext) {
        let buffers = self.buffers.items();
        let mut iter = buffers.iter();
        let Some(mut metadata) = iter.next().and_then(|buffer| buffer.metadata()) else {
            return;
        };
        for buffer in iter {
            let Some(other) = buffer.metadata() else {
                return;
            };
            metadata.duration = metadata.duration.max(other.duration);
            metadata.width = metadata.width.max(other.width);
            metadata.height = metadata.height.max(other.height);
            metadata.audio_tracks.extend(other.audio_tracks);
            metadata.video_tracks.extend(other.video_tracks);
        }
        if let Some(element) = self.element.get() {
            element.playback_metadata_updated(cx, &metadata);
        }
    }

    pub(crate) fn extend_duration(&self, end: f64) {
        if end > self.Duration()
            && let Some(element) = self.element.get()
        {
            self.cutoff.set(None);
            self.duration.set(end);
            element.set_media_duration(end);
        }
    }

    pub(crate) fn has_explicit_duration(&self) -> bool {
        !self.duration.get().is_nan()
    }

    pub(crate) fn ended(&self) -> bool {
        self.ended.get()
    }
    pub(crate) fn buffered(&self) -> Option<TimeRangesContainer> {
        let ranges = self
            .active
            .items()
            .iter()
            .map(|buffer| buffer.ranges())
            .collect::<Option<Vec<_>>>()?;
        super::mp4_init::intersect(ranges, self.ended())
    }
    pub(crate) fn single_buffer(&self) -> bool {
        self.buffers.items().len() == 1
    }
    pub(crate) fn trim(&self, end: f64) {
        self.cutoff
            .set(Some(self.cutoff.get().unwrap_or(end).min(end)));
    }
    pub(crate) fn cutoff(&self) -> Option<f64> {
        self.cutoff.get()
    }
    pub(crate) fn activate(&self, buffer: &SourceBuffer) {
        if !self.active.contains(buffer) {
            self.active.add(buffer);
        }
    }
    fn stop_muxer(&self) {
        if let Some(timer) = self.poll.take() {
            self.global().unschedule_callback(timer);
        }
        self.muxer.borrow_mut().take();
    }

    pub(crate) fn append(&self, buffer: &SourceBuffer, bytes: Vec<u8>) -> Result<(), ()> {
        let buffers = self.buffers.items();
        if buffers.len() == 1 {
            return self
                .element()
                .map_err(|_| ())?
                .queue_media_segment(Some(bytes));
        }
        if self.muxer.borrow().is_none() {
            let audio = buffers.iter().find(|b| b.is_audio()).ok_or(())?;
            let video = buffers.iter().find(|b| !b.is_audio()).ok_or(())?;
            let muxer = ServoMedia::get()
                .segment_muxer(audio.is_mp4(), video.is_mp4())
                .ok_or(())?;
            self.muxer.borrow_mut().replace(muxer);
            self.schedule();
        }
        self.muxer
            .borrow()
            .as_ref()
            .ok_or(())?
            .push(buffer.is_audio(), bytes)
    }

    fn schedule(&self) {
        self.poll.set(Some(self.global().schedule_callback(
            OneshotTimerCallback::MediaSegments(Dom::from_ref(self)),
            Duration::from_millis(20),
        )));
    }

    pub(crate) fn drain(&self, cx: &mut JSContext) {
        self.poll.set(None);
        let Some(element) = self.element.get() else {
            return;
        };
        let result = (|| {
            let muxer = self.muxer.borrow();
            let muxer = muxer.as_ref().ok_or(())?;
            if element.media_segment_bytes() < 4 * 1024 * 1024
                && let Some(bytes) = muxer.pull()?
            {
                element.queue_media_segment(Some(bytes))?;
            }
            if self.ended.get() && muxer.ended() {
                element.queue_media_segment(None)?;
                return Ok(true);
            }
            Ok(false)
        })();
        match result {
            Ok(false) => self.schedule(),
            Ok(true) => self.stop_muxer(),
            Err(()) => {
                self.stop_muxer();
                element.media_source_error(cx, false);
            },
        }
    }

    pub(crate) fn live_range(&self) -> Option<(f64, f64)> {
        self.live.get()
    }
    fn notify(&self, name: &'static str) {
        let target = Trusted::new(self);
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(media_source_event: move |cx| {
              target.root().target.fire_event(cx, Atom::from(name));
            }));
    }
    pub(crate) fn supported(kind: &str) -> bool {
        let Ok(parsed) = kind.trim().parse::<mime::Mime>() else {
            return false;
        };
        let media = ServoMedia::get();
        if !media.supports_media_playback() {
            return false;
        }
        let container = parsed.essence_str();
        let video = parsed.type_() == mime::VIDEO;
        let webm = matches!(container, "video/webm" | "audio/webm");
        let mp4 = matches!(container, "video/mp4" | "audio/mp4");
        if !webm && !mp4 {
            return matches!(container, "audio/mpeg" | "audio/aac")
                && parsed.params().count() == 0
                && media.can_play_type(container) != SupportsMediaType::No;
        }
        let Some(codecs) = parsed.get_param("codecs") else {
            return false;
        };
        if parsed
            .params()
            .filter(|(name, _)| *name == "codecs")
            .count()
            != 1
        {
            return false;
        }
        // Intersect container restrictions with the installed decoder registry.
        for raw in codecs.as_str().split(',') {
            let codec = raw.trim().to_ascii_lowercase();
            let id = codec.split('.').next().unwrap_or_default();
            let valid = match id {
                "avc1" | "avc3" => {
                    video
                        && mp4
                        && codec.len() == 11
                        && codec[5..].bytes().all(|b| b.is_ascii_hexdigit())
                },
                "vp8" | "vp9" => video && webm,
                "vp09" | "av01" => video,
                "vorbis" => webm,
                "opus" | "flac" => codec == "opus" || mp4,
                "mp4a" => {
                    mp4 && matches!(
                        codec.as_str(),
                        "mp4a.40.2"
                            | "mp4a.40.5"
                            | "mp4a.40.29"
                            | "mp4a.67"
                            | "mp4a.69"
                            | "mp4a.6b"
                    )
                },
                _ => false,
            };
            if !valid
                || media.can_play_type(&format!("{container}; codecs=\"{codec}\""))
                    != SupportsMediaType::Probably
            {
                return false;
            }
        }
        true
    }

    pub(crate) fn resume_appending(&self) -> Fallible<()> {
        if self.ended.get() {
            let element = self.element()?;
            element.reopen_media_segments()?;
            self.ended.set(false);
            for buffer in self.active.items() {
                buffer.invalidate_ranges();
            }
            self.notify("sourceopen");
        }
        self.open()
    }

    pub(crate) fn open(&self) -> Fallible<()> {
        if self.ReadyState() != ReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        Ok(())
    }
    fn idle(&self) -> Fallible<()> {
        self.open()?;
        if self.buffers.items().iter().any(|b| b.Updating()) {
            return Err(Error::InvalidState(None));
        }
        Ok(())
    }
}
impl MediaSourceMethods<crate::DomTypeHolder> for MediaSource {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> Fallible<DomRoot<Self>> {
        let buffers = SourceBufferList::new(cx, window);
        let active = SourceBufferList::new(cx, window);
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                element: Default::default(),
                buffers: Dom::from_ref(&buffers),
                active: Dom::from_ref(&active),
                muxer: Default::default(),
                poll: Cell::new(None),
                ended: Cell::new(false),
                duration: Cell::new(f64::NAN),
                cutoff: Cell::new(None),
                live: Cell::new(None),
            }),
            window.as_global_scope(),
            proto,
        ))
    }
    fn SourceBuffers(&self) -> DomRoot<SourceBufferList> {
        DomRoot::from_ref(&*self.buffers)
    }
    fn ActiveSourceBuffers(&self) -> DomRoot<SourceBufferList> {
        DomRoot::from_ref(&*self.active)
    }
    fn ReadyState(&self) -> ReadyState {
        if self.element.get().is_none() {
            ReadyState::Closed
        } else if self.ended.get() {
            ReadyState::Ended
        } else {
            ReadyState::Open
        }
    }
    fn Duration(&self) -> f64 {
        if self.duration.get().is_nan()
            && let Some(element) = self.element.get()
        {
            return element.Duration();
        }
        self.duration.get()
    }
    fn SetDuration(&self, value: f64) -> Fallible<()> {
        if value.is_nan() || value < 0. {
            return Err(Error::Type(c"Invalid duration".to_owned()));
        }
        self.idle()?;
        let mut adjusted = value;
        for buffer in self.buffers.items() {
            let (latest, end) = buffer.duration_limits();
            if value < latest {
                return Err(Error::InvalidState(None));
            }
            adjusted = adjusted.max(end);
        }
        let value = adjusted;
        self.duration.set(value);
        self.element()?.set_media_duration(value);
        Ok(())
    }
    fn CanConstructInDedicatedWorker(_: &Window) -> bool {
        false
    }
    fn IsTypeSupported(_: &Window, kind: DOMString) -> bool {
        Self::supported(&kind.to_string())
    }
    fn AddSourceBuffer(
        &self,
        cx: &mut JSContext,
        kind: DOMString,
    ) -> Fallible<DomRoot<SourceBuffer>> {
        if kind.is_empty() {
            return Err(Error::Type(c"Empty content type".to_owned()));
        }
        if !Self::supported(&kind.to_string()) {
            return Err(Error::NotSupported(None));
        }
        self.open()?;
        let audio = kind
            .to_string()
            .trim()
            .to_ascii_lowercase()
            .starts_with("audio/");
        if self.buffers.items().iter().any(|b| b.is_audio() == audio)
            || self.active.first().is_some()
        {
            return Err(Error::QuotaExceeded {
                quota: None,
                requested: None,
            });
        }
        let buffer = SourceBuffer::new(cx, self, kind.to_string());
        self.buffers.add(&buffer);
        Ok(buffer)
    }
    fn RemoveSourceBuffer(&self, buffer: &SourceBuffer) -> Fallible<()> {
        if !self.buffers.contains(buffer) {
            return Err(Error::NotFound(None));
        }
        buffer.detach();
        self.stop_muxer();
        self.active.remove(buffer);
        self.buffers.remove(buffer);
        Ok(())
    }
    fn EndOfStream(&self, error: Option<EndOfStreamError>) -> Fallible<()> {
        self.idle()?;
        let element = self.element()?;
        if let Some(error) = error {
            let target = Trusted::new(self);
            let attached = Trusted::new(&*element);
            self.global()
                .task_manager()
                .media_element_task_source()
                .queue(task!(media_source_error: move |cx| {
                    if let Some(element) = target.root().element.get() && element == attached.root() {
                        element.media_source_error(cx, error == EndOfStreamError::Network);
                    }
                }));
        } else if let Some(muxer) = self.muxer.borrow().as_ref() {
            muxer.finish().map_err(|_| Error::InvalidState(None))?;
        } else {
            element
                .queue_media_segment(None)
                .map_err(|_| Error::InvalidState(None))?;
        }
        self.ended.set(true);
        for buffer in self.active.items() {
            buffer.invalidate_ranges();
        }
        if error.is_none() {
            let ranges = self.buffered();
            let end = if self.buffers.items().is_empty() {
                Some(0.)
            } else if let Some(ranges) = ranges
                && !ranges.is_empty()
            {
                ranges.end(ranges.len() - 1).ok()
            } else {
                None
            };
            if let Some(end) = end {
                self.duration.set(end);
                element.set_media_duration(end);
            }
        }
        element.resume_buffered_seek();
        self.notify("sourceended");
        Ok(())
    }
    fn SetLiveSeekableRange(&self, start: Finite<f64>, end: Finite<f64>) -> Fallible<()> {
        self.open()?;
        if *start < 0. || *end < *start {
            return Err(Error::Type(c"Invalid live range".to_owned()));
        }
        self.live.set(Some((*start, *end)));
        Ok(())
    }
    fn ClearLiveSeekableRange(&self) -> Fallible<()> {
        self.open()?;
        self.live.set(None);
        Ok(())
    }
    event_handler!(sourceopen, GetOnsourceopen, SetOnsourceopen);
    event_handler!(sourceended, GetOnsourceended, SetOnsourceended);
    event_handler!(sourceclose, GetOnsourceclose, SetOnsourceclose);
}
