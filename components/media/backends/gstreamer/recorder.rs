/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! A separate encoder per recorder. The destination's original playback
//! pipeline stays connected when a recording starts, pauses or ends.
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::{AppSink, AppSinkCallbacks, AppSrc};
use servo_media_streams::AudioRecording;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Default)]
pub(crate) struct AudioTaps(Arc<Mutex<Vec<Weak<Input>>>>);

struct Input {
    src: AppSrc,
    paused: AtomicBool,
    failed: AtomicBool,
    timestamp: AtomicU64,
    format: Mutex<Option<(u32, u32)>>,
}

impl AudioTaps {
    pub(crate) fn push(&self, buffer: &gst::Buffer, audio: &gstreamer_audio::AudioInfo) {
        let Ok(mut taps) = self.0.lock() else { return };
        taps.retain(|tap| {
            let Some(input) = tap.upgrade() else {
                return false;
            };
            if !input.paused.load(Ordering::Acquire) && input.push(buffer, audio).is_err() {
                input.failed.store(true, Ordering::Release);
                return false;
            }
            true
        });
    }
}

impl Input {
    fn push(&self, buffer: &gst::Buffer, audio: &gstreamer_audio::AudioInfo) -> Result<(), ()> {
        // Never block the render thread behind a stalled encoder.
        if self.src.current_level_bytes() > 4 * 1024 * 1024 {
            return Err(());
        }
        let key = (audio.rate(), audio.channels());
        let mut format = self.format.lock().map_err(|_| ())?;
        if self.paused.load(Ordering::Acquire) {
            return Ok(());
        }
        if *format != Some(key) {
            self.src.set_caps(Some(&audio.to_caps().map_err(|_| ())?));
            *format = Some(key);
        }
        let mut sample = buffer.clone();
        let duration = sample.duration().ok_or(())?.nseconds();
        let pts = self.timestamp.fetch_add(duration, Ordering::Relaxed);
        sample
            .make_mut()
            .set_pts(gst::ClockTime::from_nseconds(pts));
        self.src.push_buffer(sample).map(|_| ()).map_err(|_| ())
    }
}

pub(crate) struct Recorder {
    pipeline: gst::Pipeline,
    input: Arc<Input>,
    bytes: Arc<Mutex<Vec<u8>>>,
}

pub(crate) fn available() -> bool {
    [
        "appsrc",
        "audioconvert",
        "audioresample",
        "opusenc",
        "webmmux",
        "appsink",
    ]
    .iter()
    .all(|name| gst::ElementFactory::find(name).is_some())
}

impl Recorder {
    pub(crate) fn start(taps: &AudioTaps, bitrate: u32) -> Option<Box<dyn AudioRecording>> {
        let pipeline = gst::parse::launch(
            "appsrc name=input format=time is-live=true ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 ! opusenc name=encoder ! webmmux streamable=true max-cluster-duration=100000000 ! appsink name=output sync=false async=false"
        ).ok()?.downcast::<gst::Pipeline>().ok()?;
        pipeline
            .by_name("encoder")?
            .set_property("bitrate", bitrate.clamp(4000, 650000) as i32);
        let src = pipeline.by_name("input")?.downcast::<AppSrc>().ok()?;
        let sink = pipeline.by_name("output")?.downcast::<AppSink>().ok()?;
        let input = Arc::new(Input {
            src,
            paused: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            timestamp: AtomicU64::new(0),
            format: Mutex::new(None),
        });
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let output = bytes.clone();
        sink.set_callbacks(
            AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let data = sample
                        .buffer()
                        .ok_or(gst::FlowError::Error)?
                        .map_readable()
                        .map_err(|_| gst::FlowError::Error)?;
                    let mut output = output.lock().map_err(|_| gst::FlowError::Error)?;
                    if output.len().saturating_add(data.size()) > 64 * 1024 * 1024 {
                        return Err(gst::FlowError::Error);
                    }
                    output.extend_from_slice(data.as_slice());
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let recorder = Box::new(Self {
            pipeline,
            input,
            bytes,
        });
        recorder.pipeline.set_state(gst::State::Playing).ok()?;
        taps.0.lock().ok()?.push(Arc::downgrade(&recorder.input));
        Some(recorder)
    }
}

impl AudioRecording for Recorder {
    fn pause(&self, paused: bool) {
        self.input.paused.store(paused, Ordering::Release);
    }
    fn take_bytes(&self) -> Vec<u8> {
        self.bytes
            .lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default()
    }
    fn finish(self: Box<Self>) -> Result<Vec<u8>, ()> {
        self.pause(true);
        // Drain a push that already passed the pause check before sending EOS.
        drop(self.input.format.lock().map_err(|_| ())?);
        if self.input.failed.load(Ordering::Acquire) {
            return Err(());
        }
        if self.input.timestamp.load(Ordering::Acquire) == 0 {
            return Ok(Vec::new());
        }
        self.input.src.end_of_stream().map_err(|_| ())?;
        let message = self
            .pipeline
            .bus()
            .ok_or(())?
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(4),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .ok_or(())?;
        if message.type_() != gst::MessageType::Eos || self.input.failed.load(Ordering::Acquire) {
            return Err(());
        }
        Ok(self.take_bytes())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
