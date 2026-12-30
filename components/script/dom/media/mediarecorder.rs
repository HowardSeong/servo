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
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::mediastream::MediaStream;
use crate::dom::window::Window;
use crate::event_loop::timers::{OneshotTimerCallback, OneshotTimerHandle};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::BlobImpl;
use servo_media::ServoMedia;
use servo_media::streams::{AudioRecording, MediaStreamType, get_stream};
use std::cell::Cell;
use std::time::{Duration, Instant};
use stylo_atoms::Atom;

const FORMAT: &str = "audio/webm;codecs=opus";

struct Session {
    encoder: Box<dyn AudioRecording>,
    revision: u64,
    paused: bool,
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
    bitrate: u32,
    #[no_trace]
    #[ignore_malloc_size_of = "Native audio encoder"]
    session: DomRefCell<Option<Session>>,
    timer: Cell<Option<OneshotTimerHandle>>,
}

impl MediaRecorder {
    fn notify(&self, name: &'static str) {
        let receiver = Trusted::new(self);
        self.global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(media_recorder_event: move |cx| {
                receiver.root().target.fire_event(cx, Atom::from(name));
            }));
    }

    fn schedule(&self) {
        self.timer.set(Some(self.global().schedule_callback(
            OneshotTimerCallback::Recording(Dom::from_ref(self)),
            Duration::from_millis(50),
        )));
    }
    pub(crate) fn tick(&self) {
        self.timer.set(None);
        let (changed, ended, due) = {
            let session = self.session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            let tracks = self.stream.get_tracks();
            (
                self.stream.revision() != session.revision,
                !tracks.first().is_some_and(|t| t.is_live()),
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

    fn data(&self, cx: &mut JSContext, bytes: Vec<u8>, timecode: f64) {
        let blob = Blob::new(
            cx,
            &self.global(),
            BlobImpl::new_from_bytes(bytes.into(), FORMAT.to_owned()),
        );
        BlobEvent::data_available(cx, &self.global(), &blob, timecode)
            .upcast::<Event>()
            .fire(cx, &self.target);
    }

    fn emit(&self, include_empty: bool) -> Fallible<()> {
        let mut session = self.session.borrow_mut();
        let session = session.as_mut().ok_or(Error::InvalidState(None))?;
        let bytes = session.encoder.take_bytes();
        if include_empty || !bytes.is_empty() {
            let timecode = session.timecode();
            let receiver = Trusted::new(self);
            self.global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(media_recorder_data: move |cx| {
                    receiver.root().data(cx, bytes, timecode);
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
        session.encoder.pause(true);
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
                    if changed || output.is_err() {
                        recorder.target.fire_event(cx, Atom::from("error"));
                    }
                    recorder.data(cx, output.unwrap_or_default(), timecode);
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
            session.encoder.pause(paused);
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
        if !Self::IsTypeSupported(window, options.mimeType.clone()) {
            return Err(Error::NotSupported(None));
        }
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                stream: Dom::from_ref(stream),
                requested: options.mimeType.to_string(),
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
        let kind = kind.to_string();
        if !kind.is_empty() {
            let Ok(parsed) = kind.parse::<mime::Mime>() else {
                return false;
            };
            if parsed.essence_str() != "audio/webm"
                || parsed.params().any(|(key, value)| {
                    key != "codecs" || !value.as_str().eq_ignore_ascii_case("opus")
                })
            {
                return false;
            }
        }
        ServoMedia::get().supports_webm_audio_recording()
    }

    fn Stream(&self) -> DomRoot<MediaStream> {
        DomRoot::from_ref(&*self.stream)
    }

    fn MimeType(&self) -> DOMString {
        if self.session.borrow().is_some() {
            FORMAT.into()
        } else {
            self.requested.clone().into()
        }
    }

    fn AudioBitsPerSecond(&self) -> u32 {
        self.bitrate
    }

    fn VideoBitsPerSecond(&self) -> u32 {
        0
    }

    fn State(&self) -> RecordingState {
        match self.session.borrow().as_ref() {
            None => RecordingState::Inactive,
            Some(session) if session.paused => RecordingState::Paused,
            Some(_) => RecordingState::Recording,
        }
    }

    fn Start(&self, timeslice: Option<u32>) -> Fallible<()> {
        if self.session.borrow().is_some() {
            return Err(Error::InvalidState(None));
        }
        let tracks = self.stream.get_tracks();
        if !tracks.iter().any(|t| t.is_live()) {
            return Err(Error::NotSupported(None));
        }
        if tracks.len() != 1 || tracks[0].ty() != MediaStreamType::Audio {
            return Err(Error::NotSupported(None));
        }
        let track = &tracks[0];
        let encoder = get_stream(&track.id())
            .and_then(|stream| stream.lock().ok()?.record_audio(self.bitrate))
            .ok_or(Error::NotSupported(None))?;
        self.session.borrow_mut().replace(Session {
            encoder,
            revision: self.stream.revision(),
            paused: false,
            interval: timeslice.map(|ms| Duration::from_millis(ms.into())),
            last: Instant::now(),
            first: None,
        });
        self.notify("start");
        self.schedule();
        Ok(())
    }

    fn Stop(&self) {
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
