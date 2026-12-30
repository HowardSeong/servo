/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! A separate encoder per recorder. The destination's original playback
//! pipeline stays connected when a recording starts, pauses or ends.
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::{AppSink, AppSinkCallbacks, AppSrc};
use servo_media_streams::Recording;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

#[derive(Clone, Default)]
pub(crate) struct AudioTaps(Arc<Mutex<Vec<Weak<Input>>>>);

struct Input {
    src: AppSrc,
    paused: AtomicBool,
    failed: AtomicBool,
    timestamp: AtomicU64,
    audio: Mutex<RecordingAudio>,
}

// The graph can render hundreds of milliseconds ahead while the system
// audio device primes. Keep those blocks in order until their capture time,
// rather than allowing a burst to extend the recording past pause/stop.
struct RecordingAudio {
    format: Option<(u32, u32)>,
    started: Instant,
    origin: u64,
    queued_bytes: usize,
    pending: VecDeque<gst::Buffer>,
}

impl RecordingAudio {
    fn new() -> Self {
        Self {
            format: None,
            started: Instant::now(),
            origin: 0,
            queued_bytes: 0,
            pending: VecDeque::new(),
        }
    }

    fn drain(&mut self, input: &Input) -> Result<(), ()> {
        let until = self
            .origin
            .saturating_add(self.started.elapsed().as_nanos() as u64);
        while let Some(buffer) = self.pending.front() {
            let pts = input.timestamp.load(Ordering::Relaxed);
            let duration = buffer.duration().ok_or(())?.nseconds();
            if pts >= until {
                break;
            }
            let mut sample = self.pending.pop_front().ok_or(())?;
            self.queued_bytes -= sample.size();
            sample
                .make_mut()
                .set_pts(gst::ClockTime::from_nseconds(pts));
            input.src.push_buffer(sample).map_err(|_| ())?;
            input
                .timestamp
                .store(pts.saturating_add(duration), Ordering::Relaxed);
        }
        Ok(())
    }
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
        let mut clock = self.audio.lock().map_err(|_| ())?;
        if self.paused.load(Ordering::Acquire) {
            return Ok(());
        }
        if clock.format != Some(key) {
            clock.drain(self)?;
            clock.pending.clear();
            clock.queued_bytes = 0;
            self.src.set_caps(Some(&audio.to_caps().map_err(|_| ())?));
            clock.format = Some(key);
        }
        clock.queued_bytes = clock.queued_bytes.saturating_add(buffer.size());
        if clock.queued_bytes > 4 * 1024 * 1024 {
            return Err(());
        }
        clock.pending.push_back(buffer.clone());
        clock.drain(self)
    }
}

pub(crate) struct Recorder {
    pipeline: gst::Pipeline,
    input: Option<Arc<Input>>,
    video: Option<AppSrc>,
    has_frame: AtomicBool,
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

pub(crate) fn video_available() -> bool {
    [
        "appsrc",
        "videoconvert",
        "vp8enc",
        "webmmux",
        "appsink",
        "queue",
    ]
    .iter()
    .all(|name| gst::ElementFactory::find(name).is_some())
}

impl Recorder {
    pub(crate) fn start(
        container: servo_media_streams::RecordingContainer,
        taps: Option<&AudioTaps>,
        video: Option<(u32, u32)>,
        bitrate: u32,
        video_rate: u32,
    ) -> Option<Box<dyn Recording>> {
        let mux = match container {
            servo_media_streams::RecordingContainer::WebM => "webmmux",
            servo_media_streams::RecordingContainer::Matroska => "matroskamux",
        };
        let mut description = format!(
            "{mux} name=mux streamable=true max-cluster-duration=100000000 ! appsink name=output sync=false async=false"
        );
        if taps.is_some() {
            description.push_str(" appsrc name=input format=time is-live=true ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 ! opusenc name=encoder ! queue ! mux.audio_0");
        }
        if video.is_some() {
            description.push_str(" appsrc name=video format=time is-live=true ! videoconvert ! video/x-raw,format=I420 ! vp8enc name=vp8 deadline=1 keyframe-max-dist=60 ! queue ! mux.video_0");
        }
        let pipeline = gst::parse::launch(&description)
            .ok()?
            .downcast::<gst::Pipeline>()
            .ok()?;
        let video = if let Some((width, height)) = video {
            let src = pipeline.by_name("video")?.downcast::<AppSrc>().ok()?;
            pipeline
                .by_name("vp8")?
                .set_property("target-bitrate", video_rate.clamp(1000, 100000000) as i32);
            src.set_caps(Some(
                &gst::Caps::builder("video/x-raw")
                    .field("format", "RGBA")
                    .field("width", i32::try_from(width).ok()?)
                    .field("height", i32::try_from(height).ok()?)
                    .field("framerate", gst::Fraction::new(0, 1))
                    .build(),
            ));
            Some(src)
        } else {
            None
        };
        let input = if taps.is_some() {
            pipeline
                .by_name("encoder")?
                .set_property("bitrate", bitrate.clamp(4000, 650000) as i32);
            let src = pipeline.by_name("input")?.downcast::<AppSrc>().ok()?;
            Some(Arc::new(Input {
                src,
                paused: AtomicBool::new(false),
                failed: AtomicBool::new(false),
                timestamp: AtomicU64::new(0),
                audio: Mutex::new(RecordingAudio::new()),
            }))
        } else {
            None
        };
        let sink = pipeline.by_name("output")?.downcast::<AppSink>().ok()?;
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
            video,
            has_frame: AtomicBool::new(false),
            bytes,
        });
        recorder.pipeline.set_state(gst::State::Playing).ok()?;
        if let (Some(taps), Some(input)) = (taps, &recorder.input) {
            taps.0.lock().ok()?.push(Arc::downgrade(input));
        }
        Some(recorder)
    }
}

impl Recording for Recorder {
    fn has_data(&self) -> bool {
        self.bytes.lock().is_ok_and(|bytes| !bytes.is_empty())
    }
    fn video_frame(&self, rgba: Vec<u8>, pts_ns: u64, duration_ns: u64) -> Result<(), ()> {
        let video = self.video.as_ref().ok_or(())?;
        if video.current_level_bytes() > 16 * 1024 * 1024 {
            return Ok(());
        }
        let mut buffer = gst::Buffer::from_mut_slice(rgba);
        let frame = buffer.make_mut();
        frame.set_pts(gst::ClockTime::from_nseconds(pts_ns));
        frame.set_duration(gst::ClockTime::from_nseconds(duration_ns));
        video.push_buffer(buffer).map_err(|_| ())?;
        self.has_frame.store(true, Ordering::Release);
        Ok(())
    }
    fn pause(&self, paused: bool) {
        if let Some(input) = &self.input {
            let Ok(mut clock) = input.audio.lock() else {
                input.failed.store(true, Ordering::Release);
                return;
            };
            if input.paused.swap(paused, Ordering::AcqRel) == paused {
                return;
            }
            if paused {
                if clock.drain(input).is_err() {
                    input.failed.store(true, Ordering::Release);
                }
                clock.pending.clear();
                clock.queued_bytes = 0;
            } else {
                clock.started = Instant::now();
                clock.origin = input.timestamp.load(Ordering::Relaxed);
            }
        }
    }
    fn take_bytes(&self) -> Vec<u8> {
        self.bytes
            .lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default()
    }
    fn finish(self: Box<Self>) -> Result<Vec<u8>, ()> {
        self.pause(true);
        let mut has_data = self.has_frame.load(Ordering::Acquire);
        if let Some(input) = &self.input {
            if input.failed.load(Ordering::Acquire) {
                return Err(());
            }
            has_data |= input.timestamp.load(Ordering::Acquire) > 0;
            input.src.end_of_stream().map_err(|_| ())?;
        }
        if let Some(video) = &self.video {
            video.end_of_stream().map_err(|_| ())?;
        }
        if !has_data {
            return Ok(Vec::new());
        }
        let message = self
            .pipeline
            .bus()
            .ok_or(())?
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(4),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .ok_or(())?;
        if message.type_() != gst::MessageType::Eos {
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
