/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::MediaRecorderBinding::{
    MediaRecorderMethods, MediaRecorderOptions, RecordingState,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::blob::Blob;
use crate::dom::blobevent::BlobEvent;
use crate::dom::domexception::{DOMErrorName, DOMException};
use crate::dom::errorevent::ErrorEvent;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::mediastream::MediaStream;
use crate::dom::window::Window;
use crate::event_loop::timers::{OneshotTimerCallback, OneshotTimerHandle};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsval::UndefinedValue;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::BlobImpl;
use servo_media::ServoMedia;
use servo_media::streams::RecordingContainer;
use servo_media::streams::{MediaStreamType, Recording};
use std::cell::Cell;
use std::time::{Duration, Instant};
use stylo_atoms::Atom;

const FORMAT: &str = "audio/webm;codecs=opus";

struct VideoClock {
    size: (u32, u32),
    start: Instant,
    last: Option<Duration>,
    pause: Option<Instant>,
}

impl VideoClock {
    fn capture(
        &mut self,
        track: &crate::dom::mediastreamtrack::MediaStreamTrack,
        encoder: &dyn Recording,
    ) -> Result<(), ()> {
        let rate = track.rate().min(60.);
        let elapsed = self.start.elapsed();
        if let Some(last) = self.last {
            if rate == 0. || (elapsed - last).as_secs_f64() < 1. / rate {
                return Ok(());
            }
        }
        let canvas = track.canvas().ok_or(())?;
        // A canvas can become tainted after captureStream() or start().
        if !canvas.origin_is_clean() {
            return Err(());
        }
        let mut snapshot = canvas.get_image_data().ok_or(())?;
        if (snapshot.size().width, snapshot.size().height) != self.size {
            return Err(());
        }
        snapshot.transform(
            pixels::SnapshotAlphaMode::AsOpaque {
                premultiplied: true,
            },
            pixels::SnapshotPixelFormat::RGBA,
        );
        let duration = 1_000_000_000. / rate.max(1.);
        encoder.video_frame(
            snapshot.as_raw_bytes().to_vec(),
            elapsed.as_nanos() as u64,
            duration as u64,
        )?;
        self.last = Some(elapsed);
        Ok(())
    }
}

struct Session {
    encoder: Box<dyn Recording>,
    format: &'static str,
    video: Option<VideoClock>,
    revision: u64,
    paused: bool,
    started: bool,
    interval: Option<Duration>,
    last: Instant,
    first: Option<Instant>,
}
impl Session {
    fn timecode(&mut self) -> f64 {
        self.last = Instant::now();
        self.last
            .duration_since(*self.first.get_or_insert(self.last))
            .as_secs_f64()
            * 1000.
    }
}
#[dom_struct]
pub(crate) struct MediaRecorder {
    target: EventTarget,
    stream: Dom<MediaStream>,
    requested: String,
    pending_error: Cell<bool>,
    bitrate: u32,
    video_bitrate: u32,
    #[no_trace]
    #[ignore_malloc_size_of = "Native audio encoder"]
    session: DomRefCell<Option<Session>>,
    timer: Cell<Option<OneshotTimerHandle>>,
}

impl MediaRecorder {
    pub(crate) fn supports_type(kind: &str) -> bool {
        Self::recording_type(kind, false).is_some()
    }

    // https://w3c.github.io/mediacapture-record/#dom-mediarecorder-istypesupported
    // Only legacy codec identifiers participate in the synchronous check.
    fn recording_type(kind: &str, defer_new: bool) -> Option<RecordingContainer> {
        let backend = ServoMedia::get();
        if kind.is_empty() {
            return Some(RecordingContainer::WebM);
        }
        let kind = kind.to_ascii_lowercase();
        let (base, parameters) = kind.split_once(';').unwrap_or((&kind, ""));
        let (ty, subtype) = base.trim().split_once('/')?;
        let container = match subtype {
            "webm" => RecordingContainer::WebM,
            "matroska" | "x-matroska" if backend.supports_matroska_recording() => {
                RecordingContainer::Matroska
            },
            _ => return None,
        };
        match ty {
            "audio" if backend.supports_webm_audio_recording() => {},
            "video" if backend.supports_webm_video_recording() => {},
            _ => return None,
        }
        if parameters.is_empty() {
            return (!kind.contains(';')).then_some(container);
        }
        let (key, value) = parameters.split_once('=')?;
        if key.trim() != "codecs" {
            return None;
        }
        let value = value.trim();
        let codecs = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        let (mut audio, mut video) = (false, false);
        for codec in codecs.split(',') {
            let codec = codec.trim();
            if codec.is_empty()
                || !codec
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            {
                return None;
            }
            match codec.split('.').next()? {
                "vp8" if !video && ty == "video" => video = true,
                "opus" if !audio && backend.supports_webm_audio_recording() => audio = true,
                "vp8" | "opus" | "vp9" | "h264" | "avc1" | "av1" | "av01" | "hvc1" | "hev1"
                | "avc3" | "pcm" | "vorbis" | "mp4a" => return None,
                _ if defer_new => {},
                _ => return None,
            }
        }
        Some(container)
    }

    fn report_error(&self, cx: &mut JSContext, name: DOMErrorName) {
        let global = self.global();
        let error = DOMException::new(cx, &global, name);
        rooted!(&in(cx) let mut value=UndefinedValue());
        error.to_jsval(cx, value.handle_mut());
        let event = ErrorEvent::new(
            cx,
            &global,
            Atom::from("error"),
            false.into(),
            false.into(),
            DOMString::new(),
            DOMString::new(),
            0,
            0,
            value.handle(),
        );
        event.upcast::<Event>().fire(cx, &self.target);
    }

    fn notify(&self, name: &'static str) {
        let receiver = Trusted::new(self);
        self.global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(media_recorder_event: move |cx| {
                receiver.root().target.fire_event(cx, Atom::from(name));
            }));
    }

    // Report start once the muxer has produced data. Synchronous operations
    // that end or interrupt startup still need an ordered start notification.
    fn ensure_started(&self, session: &mut Session) {
        if !session.started {
            session.started = true;
            self.notify("start");
        }
    }

    fn schedule(&self) {
        self.timer.set(Some(
            self.global().schedule_callback(
                OneshotTimerCallback::Recording(Dom::from_ref(self)),
                Duration::from_millis(
                    if self
                        .session
                        .borrow()
                        .as_ref()
                        .is_some_and(|s| s.video.is_some())
                    {
                        16
                    } else {
                        50
                    },
                ),
            ),
        ));
    }
    pub(crate) fn tick(&self) {
        self.timer.set(None);
        let (changed, ended, due) = {
            let mut session = self.session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return;
            };
            let tracks = self.stream.get_tracks();
            let mut changed = self.stream.revision() != session.revision;
            if !changed && !session.paused {
                if let Some(video) = &mut session.video
                    && let Some(track) = tracks
                        .iter()
                        .find(|t| t.ty() == MediaStreamType::Video && t.is_live())
                {
                    changed = video.capture(track, &*session.encoder).is_err();
                }
                if !tracks
                    .iter()
                    .any(|t| t.ty() == MediaStreamType::Audio && t.is_live())
                {
                    session.encoder.pause(true);
                }
            }
            if !session.started && session.encoder.has_data() {
                self.ensure_started(session);
            }
            (
                changed,
                !tracks.iter().any(|t| t.is_live()),
                !session.paused
                    && session
                        .interval
                        .is_some_and(|interval| session.last.elapsed() >= interval),
            )
        };
        if changed || ended {
            self.finish(changed);
            return;
        }
        if due {
            let _ = self.emit(false);
        }
        self.schedule();
    }

    fn data(&self, cx: &mut JSContext, bytes: Vec<u8>, timecode: f64, format: &'static str) {
        let blob = Blob::new(
            cx,
            &self.global(),
            BlobImpl::new_from_bytes(bytes.into(), format.to_owned()),
        );
        BlobEvent::data_available(cx, &self.global(), &blob, timecode)
            .upcast::<Event>()
            .fire(cx, &self.target);
    }

    fn emit(&self, include_empty: bool) -> Fallible<()> {
        let mut session = self.session.borrow_mut();
        let session = session.as_mut().ok_or(Error::InvalidState(None))?;
        if include_empty {
            self.ensure_started(session);
        }
        let bytes = session.encoder.take_bytes();
        if include_empty || !bytes.is_empty() {
            let format = session.format;
            let timecode = session.timecode();
            let receiver = Trusted::new(self);
            self.global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(media_recorder_data: move |cx| {
                    receiver.root().data(cx, bytes, timecode,format);
                }));
        }
        Ok(())
    }

    fn finish(&self, changed: bool) {
        let Some(mut session) = self.session.borrow_mut().take() else {
            return;
        };
        if let Some(handle) = self.timer.take() {
            self.global().unschedule_callback(handle);
        }
        self.ensure_started(&mut session);
        session.encoder.pause(true);
        let format = session.format;
        let timecode = session.timecode();
        let receiver = Trusted::new(self);
        let tasks = self
            .global()
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        if std::thread::Builder::new()
            .name("MediaRecorder flush".into())
            .spawn(move || {
                let output = session.encoder.finish();
                tasks.queue(task!(media_recorder_end: move |cx| {
                    let recorder = receiver.root();
                    if changed {
                        recorder.report_error(cx, DOMErrorName::InvalidModificationError);
                    } else if output.is_err() {
                        recorder.report_error(cx, DOMErrorName::OperationError);
                    }
                    recorder.data(cx, output.unwrap_or_default(), timecode,format);
                    recorder.target.fire_event(cx, Atom::from("stop"));
                }));
            })
            .is_err()
        {
            self.notify("error");
            self.notify("stop");
        }
    }

    fn set_paused(&self, paused: bool) -> Fallible<()> {
        let mut session = self.session.borrow_mut();
        let session = session.as_mut().ok_or(Error::InvalidState(None))?;
        if session.paused != paused {
            self.ensure_started(session);
            session.encoder.pause(paused);
            if let Some(video) = &mut session.video {
                if paused {
                    video.pause = Some(Instant::now())
                } else if let Some(start) = video.pause.take() {
                    video.start += start.elapsed();
                }
            }
            session.paused = paused;
            self.notify(if paused { "pause" } else { "resume" });
        }
        Ok(())
    }
}
impl MediaRecorderMethods<crate::DomTypeHolder> for MediaRecorder {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        stream: &MediaStream,
        options: &MediaRecorderOptions,
    ) -> Fallible<DomRoot<Self>> {
        if Self::recording_type(&options.mimeType.to_string(), true).is_none() {
            return Err(Error::NotSupported(None));
        }
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                stream: Dom::from_ref(stream),
                requested: options.mimeType.to_string(),
                pending_error: Cell::new(false),
                video_bitrate: options.videoBitsPerSecond.unwrap_or(2500000),
                bitrate: options
                    .bitsPerSecond
                    .or(options.audioBitsPerSecond)
                    .unwrap_or(128000)
                    .clamp(4000, 650000),
                session: DomRefCell::new(None),
                timer: Cell::new(None),
            }),
            window.as_global_scope(),
            proto,
        ))
    }

    fn IsTypeSupported(_: &Window, kind: DOMString) -> bool {
        Self::supports_type(&kind.to_string())
    }

    fn Stream(&self) -> DomRoot<MediaStream> {
        DomRoot::from_ref(&*self.stream)
    }

    fn MimeType(&self) -> DOMString {
        if let Some(session) = self.session.borrow().as_ref().filter(|s| s.started) {
            session.format.into()
        } else {
            self.requested.clone().into()
        }
    }

    fn AudioBitsPerSecond(&self) -> u32 {
        self.bitrate
    }

    fn VideoBitsPerSecond(&self) -> u32 {
        self.video_bitrate
    }

    fn State(&self) -> RecordingState {
        if self.pending_error.get() {
            return RecordingState::Recording;
        }
        match self.session.borrow().as_ref() {
            None => RecordingState::Inactive,
            Some(session) if session.paused => RecordingState::Paused,
            Some(_) => RecordingState::Recording,
        }
    }

    fn Start(&self, timeslice: Option<u32>) -> Fallible<()> {
        if self.pending_error.get() || self.session.borrow().is_some() {
            return Err(Error::InvalidState(None));
        }
        let tracks = self.stream.get_tracks();
        if !tracks.iter().any(|t| t.is_live()) {
            return Err(Error::NotSupported(None));
        }
        let Some(container) = Self::recording_type(&self.requested, false) else {
            self.pending_error.set(true);
            let receiver = Trusted::new(self);
            self.global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(unsupported_recording: move |cx| {
                    let recorder = receiver.root();
                    if recorder.pending_error.replace(false) {
                        recorder.report_error(cx, DOMErrorName::NotSupportedError);
                        recorder.target.fire_event(cx, Atom::from("stop"));
                    }
                }));
            return Ok(());
        };
        let mut audio = None;
        let mut video = None;
        for track in tracks.iter().filter(|t| t.is_live()) {
            match track.ty() {
                MediaStreamType::Audio if audio.is_none() => audio = Some(track.id()),
                MediaStreamType::Video if video.is_none() => {
                    let canvas = track.canvas().ok_or(Error::NotSupported(None))?;
                    if !canvas.origin_is_clean() {
                        return Err(Error::Security(None));
                    }
                    let size = canvas.get_size();
                    if size.is_empty() || size.width > 16383 || size.height > 16383 {
                        return Err(Error::NotSupported(None));
                    }
                    video = Some((size.width, size.height));
                },
                _ => return Err(Error::NotSupported(None)),
            }
        }
        if video.is_some()
            && self
                .requested
                .trim()
                .to_ascii_lowercase()
                .starts_with("audio/")
        {
            return Err(Error::NotSupported(None));
        }
        let format = match (container, video.is_some(), audio.is_some()) {
            (RecordingContainer::Matroska, true, true) => "video/matroska;codecs=vp8,opus",
            (RecordingContainer::Matroska, true, false) => "video/matroska;codecs=vp8",
            (RecordingContainer::Matroska, false, _) => "audio/matroska;codecs=opus",
            (_, true, true) => "video/webm;codecs=vp8,opus",
            (_, true, false) => "video/webm;codecs=vp8",
            _ => FORMAT,
        };
        let encoder = ServoMedia::get()
            .record_stream(container, audio, video, self.bitrate, self.video_bitrate)
            .ok_or(Error::NotSupported(None))?;
        self.session.borrow_mut().replace(Session {
            encoder,
            format,
            video: video.map(|size| VideoClock {
                size,
                start: Instant::now(),
                last: None,
                pause: None,
            }),
            revision: self.stream.revision(),
            paused: false,
            started: false,
            interval: timeslice.map(|ms| Duration::from_millis(ms.into())),
            last: Instant::now(),
            first: None,
        });
        self.schedule();
        Ok(())
    }

    fn Stop(&self) {
        if self.pending_error.replace(false) {
            self.notify("stop");
            return;
        }
        self.finish(false)
    }

    fn Pause(&self) -> Fallible<()> {
        self.set_paused(true)
    }

    fn Resume(&self) -> Fallible<()> {
        self.set_paused(false)
    }

    fn RequestData(&self) -> Fallible<()> {
        self.emit(true)
    }
    event_handler!(start, GetOnstart, SetOnstart);
    event_handler!(stop, GetOnstop, SetOnstop);
    event_handler!(pause, GetOnpause, SetOnpause);
    event_handler!(resume, GetOnresume, SetOnresume);
    event_handler!(dataavailable, GetOndataavailable, SetOndataavailable);
    event_handler!(error, GetOnerror, SetOnerror);
}
