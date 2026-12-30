/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Demux independent MSE tracks and re-interleave their encoded packets.
//! A bounded sink lets the existing player control downstream consumption.
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::{AppSink, AppSrc};
pub(crate) struct SegmentMuxer {
    pipeline: gst::Pipeline,
    audio: AppSrc,
    video: AppSrc,
    output: AppSink,
}
impl SegmentMuxer {
    pub(crate) fn new(
        audio_mp4: bool,
        video_mp4: bool,
    ) -> Option<Box<dyn servo_media_streams::SegmentMuxer>> {
        let demux = |mp4| if mp4 { "qtdemux" } else { "matroskademux" };
        let description = format!(
            "matroskamux name=mux streamable=true max-cluster-duration=100000000 ! appsink name=output sync=false async=false max-buffers=128 \
 appsrc name=audio format=bytes ! {} ! queue ! mux.audio_0 \
 appsrc name=video format=bytes ! {} ! queue ! mux.video_0",
            demux(audio_mp4),
            demux(video_mp4)
        );
        let pipeline = gst::parse::launch(&description)
            .ok()?
            .downcast::<gst::Pipeline>()
            .ok()?;
        let output = pipeline.by_name("output")?.downcast::<AppSink>().ok()?;
        let audio = pipeline.by_name("audio")?.downcast::<AppSrc>().ok()?;
        let video = pipeline.by_name("video")?.downcast::<AppSrc>().ok()?;
        let muxer = Box::new(Self {
            pipeline,
            audio,
            video,
            output,
        });
        muxer.pipeline.set_state(gst::State::Playing).ok()?;
        Some(muxer)
    }
}
impl servo_media_streams::SegmentMuxer for SegmentMuxer {
    fn push(&self, audio: bool, payload: Vec<u8>) -> Result<(), ()> {
        let input = if audio { &self.audio } else { &self.video };
        if input
            .current_level_bytes()
            .saturating_add(payload.len() as u64)
            > 64 * 1024 * 1024
        {
            return Err(());
        }
        input
            .push_buffer(gst::Buffer::from_mut_slice(payload))
            .map_err(|_| ())?;
        Ok(())
    }
    fn finish(&self) -> Result<(), ()> {
        self.audio.end_of_stream().map_err(|_| ())?;
        self.video.end_of_stream().map_err(|_| ())?;
        Ok(())
    }
    fn pull(&self) -> Result<Option<Vec<u8>>, ()> {
        if self
            .pipeline
            .bus()
            .ok_or(())?
            .pop_filtered(&[gst::MessageType::Error])
            .is_some()
        {
            return Err(());
        }
        let mut bytes = Vec::new();
        while bytes.len() < 1024 * 1024 {
            let Some(sample) = self.output.try_pull_sample(gst::ClockTime::ZERO) else {
                break;
            };
            let map = sample.buffer().ok_or(())?.map_readable().map_err(|_| ())?;
            bytes.extend_from_slice(map.as_slice());
        }
        Ok((!bytes.is_empty()).then_some(bytes))
    }
    fn ended(&self) -> bool {
        self.output.is_eos()
    }
}
impl Drop for SegmentMuxer {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
