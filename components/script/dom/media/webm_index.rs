/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Index unlaced WebM video with a declared DefaultDuration. Leave other
//! streams to the decoder. Never interpret compressed frame bytes as EBML.
use crate::dom::timeranges::TimeRangesContainer;
use malloc_size_of_derive::MallocSizeOf;

const SEGMENT: u64 = 0x18538067;
const CLUSTER: u64 = 0x1f43b675;
const TRACKS: u64 = 0x1654ae6b;
const INFO: u64 = 0x1549a966;

fn uint(bytes: &[u8]) -> Option<u64> {
    if !(1..=8).contains(&bytes.len()) {
        return None;
    }
    Some(bytes.iter().fold(0, |n, b| (n << 8) | u64::from(*b)))
}

fn vint(input: &mut &[u8], id: bool) -> Option<u64> {
    let length = input.first()?.leading_zeros() as usize + 1;
    let value = uint(input.get(..length)?)?;
    *input = &input[length..];
    if id {
        return Some(value);
    }
    let mask = (1u64 << (7 * length)) - 1;
    Some(if value & mask == mask {
        u64::MAX
    } else {
        value & mask
    })
}

fn child<'a>(input: &mut &'a [u8]) -> Option<(u64, &'a [u8])> {
    let id = vint(input, true)?;
    let length = usize::try_from(vint(input, false)?).ok()?;
    let data = input.get(..length)?;
    *input = &input[length..];
    Some((id, data))
}

#[derive(Default, MallocSizeOf)]
pub(super) struct WebmIndex {
    disabled: bool,
    partial: Vec<u8>,
    scale: Option<u64>,
    track: Option<u64>,
    frame_ns: u64,
    cluster: Option<u64>,
    ranges: TimeRangesContainer,
    latest: f64,
    end: f64,
}

impl WebmIndex {
    pub(super) fn buffered(&self) -> Option<TimeRangesContainer> {
        (!self.disabled && self.track.is_some()).then(|| self.ranges.clone())
    }

    pub(super) fn limits(&self) -> (f64, f64) {
        if self.disabled {
            (0., 0.)
        } else {
            (self.latest, self.end)
        }
    }

    pub(super) fn reset_parser(&mut self) {
        self.partial.clear();
        self.cluster = None;
    }

    fn tracks(&mut self, mut data: &[u8]) -> Option<()> {
        let mut track = None;
        while !data.is_empty() {
            let (id, mut entry) = child(&mut data)?;
            if id != 0xae {
                continue;
            }
            if track.is_some() {
                return None;
            }
            let mut video = false;
            self.frame_ns = 0;
            while !entry.is_empty() {
                let (key, value) = child(&mut entry)?;
                match key {
                    0xd7 => track = Some(uint(value)?),
                    0x83 => video = uint(value)? == 1,
                    0x23e383 => self.frame_ns = uint(value)?,
                    _ => {},
                }
            }
            if !video || self.frame_ns == 0 || track.is_none() {
                return None;
            }
        }
        self.track = Some(track?);
        Some(())
    }

    fn block(&mut self, mut data: &[u8]) -> Option<()> {
        if vint(&mut data, false)? != self.track? || data.len() <= 3 || data[2] & 6 != 0 {
            return None;
        }
        let relative = i16::from_be_bytes([data[0], data[1]]);
        let ticks = self.cluster?.checked_add_signed(i64::from(relative))?;
        let scale = self.scale.unwrap_or(1_000_000);
        let start = ticks.checked_mul(scale)?;
        let end = start.checked_add(self.frame_ns)? as f64 / 1e9;
        let start = start as f64 / 1e9;
        if self.ranges.len() >= 1024 {
            return None;
        }
        // Frame duration is in nanoseconds, but timestamps are quantized
        // to ticks. Do not expose a sub-tick gap at e.g. 30 fps.
        let previous = self.end;
        let contiguous = previous > 0. && start > previous && start - previous < scale as f64 / 1e9;
        self.ranges
            .add(if contiguous { previous } else { start }, end)
            .ok()?;
        self.latest = self.latest.max(start);
        self.end = self.end.max(end);
        Some(())
    }

    fn consume(&mut self, mut input: &[u8]) -> Option<usize> {
        while !input.is_empty() {
            let original = input;
            let Some((id, size)) = vint(&mut input, true).zip(vint(&mut input, false)) else {
                if original.len() >= 16 {
                    return None;
                }
                return Some(original.len());
            };
            // These containers can have unknown size. Their children carry
            // explicit sizes, including each complete compressed block.
            if id == SEGMENT || id == CLUSTER {
                self.cluster = None;
                continue;
            }
            let size = usize::try_from(size).ok()?;
            let Some(mut payload) = input.get(..size) else {
                if size > 4 * 1024 * 1024 {
                    return None;
                }
                return Some(original.len());
            };
            input = &input[size..];
            match id {
                INFO => {
                    self.scale = None;
                    while !payload.is_empty() {
                        let (key, value) = child(&mut payload)?;
                        if key == 0x2ad7b1 {
                            self.scale = Some(uint(value).filter(|scale| *scale > 0)?);
                        }
                    }
                },
                TRACKS => self.tracks(payload)?,
                0xe7 => self.cluster = Some(uint(payload)?),
                0xa3 => self.block(payload)?,
                0xa0 => return None, // BlockGroup can override the default duration.
                _ => {},
            }
        }
        Some(0)
    }

    pub(super) fn append(&mut self, bytes: &[u8], unmodified: bool) {
        if self.disabled {
            return;
        }
        if !unmodified {
            self.disabled = true;
            self.partial = Vec::new();
            return;
        }
        // Only retain an incomplete element. For a frame arriving in many
        // appends, grow the same allocation until its payload is complete.
        let mut pending = std::mem::take(&mut self.partial);
        let input = if pending.is_empty() {
            bytes
        } else {
            pending.extend_from_slice(bytes);
            &pending[..]
        };
        let Some(remaining) = self.consume(input) else {
            self.disabled = true;
            return;
        };
        if remaining == 0 {
            return;
        }
        if remaining == pending.len() {
            self.partial = pending;
        } else {
            self.partial = input[input.len() - remaining..].to_vec();
        }
    }
}
