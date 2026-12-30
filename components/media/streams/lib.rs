/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

pub mod capture;
pub mod device_monitor;
pub mod registry;

use std::any::Any;

use malloc_size_of::MallocSizeOf;
use malloc_size_of_derive::MallocSizeOf;
pub use registry::*;

#[derive(Clone, Copy, PartialEq)]
pub enum RecordingContainer {
    WebM,
    Matroska,
}

pub trait Recording: Send {
    fn has_data(&self) -> bool;
    fn video_frame(&self, rgba: Vec<u8>, pts_ns: u64, duration_ns: u64) -> Result<(), ()>;
    fn pause(&self, paused: bool);
    fn take_bytes(&self) -> Vec<u8>;
    fn finish(self: Box<Self>) -> Result<Vec<u8>, ()>;
}

pub trait MediaStream: Any + Send {
    fn as_any(&self) -> &dyn Any;
    fn as_mut_any(&mut self) -> &mut dyn Any;
    fn set_id(&mut self, id: registry::MediaStreamId);
    fn ty(&self) -> MediaStreamType;
}

/// A MediaSocket is a way for a backend to represent a
/// yet-to-be-connected source side of a MediaStream
pub trait MediaSocket: Any + Send + MallocSizeOf {
    fn as_any(&self) -> &dyn Any;
}

/// This isn't part of the webrtc spec; it's a leaky abstaction while media streams
/// are under development and example consumers need to be able to inspect them.
pub trait MediaOutput: Send {
    fn add_stream(&mut self, stream: &registry::MediaStreamId);
}

#[derive(Clone, Copy, Debug, MallocSizeOf, PartialEq)]
pub enum MediaStreamType {
    Video,
    Audio,
}

/// Interleave independently delivered encoded tracks for a single demuxing player.
pub trait SegmentMuxer: Send {
    fn push(&self, audio: bool, payload: Vec<u8>) -> Result<(), ()>;
    fn finish(&self) -> Result<(), ()>;
    fn pull(&self) -> Result<Option<Vec<u8>>, ()>;
    fn ended(&self) -> bool;
}
