/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Playback of animated images that are too large to keep all of their frames decoded.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock};
use std::thread;

use image::Frames;
use log::warn;
use rustc_hash::FxHashMap;

use crate::default_image_codec::owned_animation_frames;
use crate::rgba8_premultiply_inplace;

/// Animations with more decoded data than this keep only their first frame in memory. The other
/// frames are decoded again when it is their turn. This is the limit that Gecko uses, see
/// `image.animated.decode-on-demand.threshold-kb`.
pub(crate) const MAXIMUM_DECODED_ANIMATION_SIZE: usize = 20 * 1024 * 1024;

/// Receives the premultiplied RGBA data of a frame on the decoding thread.
type FrameCallback = Box<dyn FnOnce(Vec<u8>) + Send>;

struct FrameRequest {
    encoded: Arc<[u8]>,
    frame_count: usize,
    frame_size: usize,
    index: usize,
    callback: FrameCallback,
}

enum Message {
    Show(u64, FrameRequest),
    Remove(u64),
}

static DECODING_THREAD: LazyLock<Sender<Message>> = LazyLock::new(|| {
    let (sender, receiver) = channel();
    if let Err(error) = thread::Builder::new()
        .name("ImageAnimation".into())
        .spawn(move || run(receiver))
    {
        warn!("Could not start the image animation thread: {error}");
    }
    sender
});

/// The encoded data of an animated image whose frames are decoded during playback.
pub struct StreamedAnimation {
    id: u64,
    encoded: Arc<[u8]>,
    frame_count: usize,
    frame_size: usize,
}

impl StreamedAnimation {
    pub(crate) fn new(encoded: &[u8], frame_count: usize, frame_size: usize) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            encoded: encoded.into(),
            frame_count,
            frame_size,
        }
    }

    /// Decode the frame at `index` on another thread, and pass its data to `callback` there. The
    /// callback is not called when a newer request replaces this one or the frame is not valid.
    pub fn request_frame(&self, index: usize, callback: impl FnOnce(Vec<u8>) + Send + 'static) {
        let _ = DECODING_THREAD.send(Message::Show(
            self.id,
            FrameRequest {
                encoded: self.encoded.clone(),
                frame_count: self.frame_count,
                frame_size: self.frame_size,
                index,
                callback: Box::new(callback),
            },
        ));
    }
}

impl Drop for StreamedAnimation {
    fn drop(&mut self) {
        let _ = DECODING_THREAD.send(Message::Remove(self.id));
    }
}

/// The playback position in one animation. Frames build on the ones before them, so going back
/// means starting over.
struct Playback {
    frames: Frames<'static>,
    next_index: usize,
    /// The frame after the last requested one, decoded ahead so that it can be shown on time.
    ahead: Option<(usize, Vec<u8>)>,
}

impl Playback {
    fn new(encoded: Arc<[u8]>) -> Option<Self> {
        Some(Self {
            frames: owned_animation_frames(encoded)?,
            next_index: 0,
            ahead: None,
        })
    }

    fn can_reach(&self, index: usize) -> bool {
        index >= self.next_index || self.ahead.as_ref().is_some_and(|(ahead, _)| *ahead == index)
    }

    fn decode(&mut self, index: usize) -> Option<Vec<u8>> {
        if let Some((ahead, data)) = self.ahead.take() &&
            ahead == index
        {
            return Some(data);
        }
        while self.next_index < index {
            self.frames.next()?.ok()?;
            self.next_index += 1;
        }
        let mut frame = self.frames.next()?.ok()?.into_buffer();
        self.next_index += 1;
        rgba8_premultiply_inplace(&mut frame);
        Some(frame.into_raw())
    }
}

fn run(receiver: Receiver<Message>) {
    let mut playbacks: FxHashMap<u64, Playback> = FxHashMap::default();
    while let Ok(message) = receiver.recv() {
        // When decoding is slower than playback, only the newest frame of each image matters.
        let mut requests = FxHashMap::default();
        for message in std::iter::once(message).chain(receiver.try_iter()) {
            match message {
                Message::Show(id, request) => {
                    requests.insert(id, request);
                },
                Message::Remove(id) => {
                    requests.remove(&id);
                    playbacks.remove(&id);
                },
            }
        }

        let mut shown = Vec::with_capacity(requests.len());
        for (id, request) in requests {
            let playback = playbacks
                .remove(&id)
                .filter(|playback| playback.can_reach(request.index))
                .or_else(|| Playback::new(request.encoded));
            let Some(mut playback) = playback else {
                continue;
            };
            let Some(data) = playback.decode(request.index) else {
                continue;
            };
            if data.len() != request.frame_size {
                continue;
            }
            (request.callback)(data);
            // After the last frame, the animation either ends or starts over.
            if request.index + 1 < request.frame_count {
                playbacks.insert(id, playback);
                shown.push((id, request.index + 1));
            }
        }

        for (id, index) in shown {
            if let Some(playback) = playbacks.get_mut(&id) {
                playback.ahead = playback.decode(index).map(|data| (index, data));
            }
        }
    }
}

#[cfg(test)]
mod test {
    use std::num::NonZeroU32;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame, Rgba, RgbaImage};

    use super::MAXIMUM_DECODED_ANIMATION_SIZE;
    use crate::{CorsStatus, DefaultImageCodec, RasterImage, load_from_memory};

    const COLORS: [[u8; 4]; 4] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];

    fn animation(size: u32) -> RasterImage {
        animation_with_repeat(size, Some(Repeat::Infinite))
    }

    fn animation_with_repeat(size: u32, repeat: Option<Repeat>) -> RasterImage {
        let mut encoded = vec![];
        let mut encoder = GifEncoder::new_with_speed(&mut encoded, 30);
        if let Some(repeat) = repeat {
            encoder.set_repeat(repeat).unwrap();
        }
        for color in COLORS {
            let buffer = RgbaImage::from_pixel(size, size, Rgba(color));
            let delay = Delay::from_saturating_duration(Duration::from_millis(50));
            encoder
                .encode_frame(Frame::from_parts(buffer, 0, 0, delay))
                .unwrap();
        }
        drop(encoder);
        load_from_memory(&DefaultImageCodec, &encoded, CorsStatus::Safe).unwrap()
    }

    #[test]
    fn gif_loop_counts() {
        let once = crate::Repeat::Finite(NonZeroU32::MIN);
        let loop_count = |repeat| animation_with_repeat(4, repeat).loop_count.unwrap();
        assert!(loop_count(None) == once);
        assert!(loop_count(Some(Repeat::Infinite)) == crate::Repeat::Infinite);
        let twice = crate::Repeat::Finite(NonZeroU32::new(2).unwrap());
        assert!(loop_count(Some(Repeat::Finite(2))) == twice);
    }

    #[test]
    fn small_animations_stay_decoded() {
        let image = animation(16);
        assert!(image.streamed_animation.is_none());
        assert_eq!(image.bytes.len(), 16 * 16 * 4 * COLORS.len());
        for (index, color) in COLORS.iter().enumerate() {
            assert_eq!(image.frame(index).unwrap().bytes[..4], *color);
        }
    }

    #[test]
    fn large_animations_decode_requested_frames() {
        let size = 1200;
        let frame_size = (size * size * 4) as usize;
        assert!(frame_size * COLORS.len() > MAXIMUM_DECODED_ANIMATION_SIZE);
        let image = animation(size);
        assert_eq!(image.bytes.len(), frame_size);
        assert_eq!(image.frames.len(), COLORS.len());
        assert!(image.is_opaque);
        assert_eq!(image.first_frame().bytes[..4], COLORS[0]);

        let streamed = image.streamed_animation.as_ref().unwrap();
        // In order, over the end, skipping ahead, repeated, and backwards.
        for index in [1, 2, 3, 0, 1, 3, 3, 2, 0] {
            let (sender, receiver) = channel();
            streamed.request_frame(index, move |data| sender.send(data).unwrap());
            let data = receiver.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!(data.len(), frame_size);
            assert_eq!(data[..4], COLORS[index]);
            assert_eq!(data[frame_size - 4..], COLORS[index]);
        }
    }
}
