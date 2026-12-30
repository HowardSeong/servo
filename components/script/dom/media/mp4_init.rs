/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Read finite movie metadata before the decoder receives any media samples.
//! Index complete fragments by presentation time without retaining sample payloads.
use crate::dom::timeranges::TimeRangesContainer;
use malloc_size_of_derive::MallocSizeOf;
use servo_media::player::metadata::Metadata;
use std::time::Duration;

fn number<const N: usize>(data: &[u8], offset: usize) -> Option<[u8; N]> {
    data.get(offset..offset.checked_add(N)?)?.try_into().ok()
}

fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let kind = number(data, 4)?;
        let (size, header) = match u32::from_be_bytes(number(data, 0)?) {
            0 => return None,
            1 => (
                usize::try_from(u64::from_be_bytes(number(data, 8)?)).ok()?,
                16,
            ),
            size => (size as usize, 8),
        };
        let content = data.get(header..size)?;
        data = data.get(size..)?;
        Some((kind, content))
    })
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data)
        .find(|(tag, _)| tag == kind)
        .map(|(_, content)| content)
}

fn ticks(data: &[u8], offset: usize) -> Option<u64> {
    match data.first()? {
        0 => Some(u32::from_be_bytes(number(data, offset)?) as u64),
        1 => Some(u64::from_be_bytes(number(data, offset)?)),
        _ => None,
    }
}

pub(super) fn metadata(data: &[u8]) -> Option<Metadata> {
    let movie = child(data, b"moov")?;
    let header = child(movie, b"mvhd")?;
    let offset = if *header.first()? == 1 { 20 } else { 12 };
    let scale = u32::from_be_bytes(number(header, offset)?);
    let duration = child(movie, b"mvex")
        .and_then(|ext| child(ext, b"mehd"))
        .and_then(|ext| ticks(ext, 4))
        .or_else(|| ticks(header, offset + 4))?;
    if scale == 0 || duration == 0 || duration == u64::MAX || duration == u32::MAX as u64 {
        return None;
    }
    let mut result = Metadata {
        duration: Some(Duration::try_from_secs_f64(duration as f64 / scale as f64).ok()?),
        width: 0,
        height: 0,
        format: "mp4".into(),
        is_seekable: false,
        video_tracks: Vec::new(),
        audio_tracks: Vec::new(),
        is_live: false,
        title: None,
    };
    for (_, track) in boxes(movie).filter(|(kind, _)| kind == b"trak").take(32) {
        let handler = child(child(track, b"mdia")?, b"hdlr")?;
        match handler.get(8..12)? {
            b"vide" => {
                let tkhd = child(track, b"tkhd")?;
                let size = match tkhd.first()? {
                    0 => 76,
                    1 => 88,
                    _ => return None,
                };
                result.width = u32::from_be_bytes(number(tkhd, size)?) >> 16;
                result.height = u32::from_be_bytes(number(tkhd, size + 4)?) >> 16;
                result.video_tracks.push("video".into());
            },
            b"soun" => result.audio_tracks.push("audio".into()),
            _ => {},
        }
    }
    (!result.video_tracks.is_empty() || !result.audio_tracks.is_empty()).then_some(result)
}

#[derive(Default, MallocSizeOf)]
pub(super) struct FragmentIndex {
    partial: Vec<u8>,
    tracks: Vec<Track>,
    pending: Vec<FragmentSpan>,
    skip: u64,
    in_mdat: bool,
}

#[derive(MallocSizeOf)]
struct FragmentSpan {
    id: u32,
    start: f64,
    last_presentation: f64,
    end: f64,
}

#[derive(MallocSizeOf)]
struct Track {
    last_presentation: f64,
    id: u32,
    scale: f64,
    shift: f64,
    default_duration: u32,
    ranges: TimeRangesContainer,
}

fn word(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(number(data, offset)?))
}

fn track_info(movie: &[u8], track: &[u8]) -> Option<Track> {
    let tkhd = child(track, b"tkhd")?;
    let id = word(tkhd, if *tkhd.first()? == 1 { 20 } else { 12 })?;
    let media = child(track, b"mdia")?;
    if !matches!(child(media, b"hdlr")?.get(8..12)?, b"soun" | b"vide") {
        return None;
    }
    let mdhd = child(media, b"mdhd")?;
    let scale = word(mdhd, if *mdhd.first()? == 1 { 20 } else { 12 })? as f64;
    if scale == 0.0 {
        return None;
    }
    let default_duration = child(movie, b"mvex")
        .and_then(|ext| {
            boxes(ext)
                .find(|(kind, data)| kind == b"trex" && word(data, 4) == Some(id))
                .and_then(|(_, data)| word(data, 12))
        })
        .unwrap_or(0);
    let mut shift = 0.0;
    if let Some(edits) = child(track, b"edts").and_then(|edts| child(edts, b"elst")) {
        let mvhd = child(movie, b"mvhd")?;
        let movie_scale = word(mvhd, if *mvhd.first()? == 1 { 20 } else { 12 })? as f64;
        if movie_scale == 0.0 {
            return None;
        }
        let wide = *edits.first()? == 1;
        for i in 0..word(edits, 4)?.min(2) as usize {
            let offset = 8 + i * if wide { 20 } else { 12 };
            let time = if wide {
                i64::from_be_bytes(number(edits, offset + 8)?)
            } else {
                i32::from_be_bytes(number(edits, offset + 4)?) as i64
            };
            if time == -1 {
                shift += ticks(edits, offset)? as f64 / movie_scale;
            } else {
                shift -= time as f64 / scale;
                break;
            }
        }
    }
    Some(Track {
        last_presentation: 0.,
        id,
        scale,
        shift,
        default_duration,
        ranges: TimeRangesContainer::default(),
    })
}

impl Track {
    // Decode time plus composition offset gives presentation time. Take the
    // extrema across samples because B frames can arrive out of order.
    fn span(&self, fragment: &[u8]) -> Option<FragmentSpan> {
        let header = child(fragment, b"tfhd")?;
        let flags = word(header, 0)?;
        let default_duration = if flags & 8 != 0 {
            word(
                header,
                8 + usize::from(flags & 1 != 0) * 8 + usize::from(flags & 2 != 0) * 4,
            )?
        } else {
            self.default_duration
        };
        let mut decode = ticks(child(fragment, b"tfdt")?, 4)? as i128;
        let mut start = i128::MAX;
        let mut latest = i128::MIN;
        let mut end = i128::MIN;
        for (_, run) in boxes(fragment).filter(|(kind, _)| kind == b"trun") {
            let flags = word(run, 0)?;
            let count = word(run, 4)?;
            let mut offset = 8 + usize::from(flags & 1 != 0) * 4 + usize::from(flags & 4 != 0) * 4;
            let stride = (flags & 0xf00).count_ones() as usize * 4;
            if offset.checked_add(stride.checked_mul(count as usize)?)? > run.len() {
                return None;
            }
            if count == 0 {
                continue;
            }
            if stride == 0 {
                start = start.min(decode);
                decode += i128::from(default_duration) * i128::from(count);
                latest = latest.max(decode - i128::from(default_duration));
                end = end.max(decode);
                continue;
            }
            for _ in 0..count {
                let duration = if flags & 0x100 != 0 {
                    word(run, offset)?
                } else {
                    default_duration
                };
                offset += stride;
                let composition = if flags & 0x800 != 0 {
                    let value = word(run, offset - 4)?;
                    if run[0] == 1 {
                        value as i32 as i128
                    } else {
                        value as i128
                    }
                } else {
                    0
                };
                start = start.min(decode + composition);
                latest = latest.max(decode + composition);
                decode += i128::from(duration);
                end = end.max(decode + composition);
            }
        }
        (end > start).then(|| FragmentSpan {
            id: self.id,
            start: (start as f64 / self.scale + self.shift).max(0.),
            last_presentation: latest as f64 / self.scale + self.shift,
            end: end as f64 / self.scale + self.shift,
        })
    }
}

impl FragmentIndex {
    pub(super) fn initialized(&self) -> bool {
        !self.tracks.is_empty()
    }

    pub(super) fn reset_parser(&mut self) {
        self.pending.clear();
        self.partial.clear();
        self.skip = 0;
        self.in_mdat = false;
    }

    // Only retain header boxes. Skip mdat payload across append boundaries
    // and publish the corresponding timestamps once the whole box has arrived.
    pub(super) fn append(&mut self, mut bytes: &[u8]) -> Option<Metadata> {
        let mut result = None;
        while !bytes.is_empty() {
            if self.skip > 0 {
                let n = self.skip.min(bytes.len() as u64);
                bytes = &bytes[n as usize..];
                self.skip -= n;
                if self.skip == 0 && self.in_mdat {
                    for span in self.pending.drain(..) {
                        if let Some(track) = self.tracks.iter_mut().find(|t| t.id == span.id) {
                            track.last_presentation =
                                track.last_presentation.max(span.last_presentation);
                            let _ = track.ranges.add(span.start, span.end);
                        }
                    }
                }
                continue;
            }
            let header = if word(&self.partial, 0) == Some(1) {
                16
            } else {
                8
            };
            if self.partial.len() < header {
                let n = bytes.len().min(header - self.partial.len());
                self.partial.extend_from_slice(&bytes[..n]);
                bytes = &bytes[n..];
                if self.partial.len() < header || (header == 8 && word(&self.partial, 0) == Some(1))
                {
                    continue;
                }
            }
            let size = if header == 16 {
                u64::from_be_bytes(number(&self.partial, 8)?)
            } else {
                u64::from(word(&self.partial, 0)?)
            };
            if size < header as u64 {
                self.skip = u64::MAX;
                break;
            }
            let kind: [u8; 4] = number(&self.partial, 4)?;
            if !matches!(&kind, b"moov" | b"moof") || size > 4 * 1024 * 1024 {
                self.skip = size - header as u64;
                self.partial.clear();
                self.in_mdat = &kind == b"mdat";
                continue;
            }
            let n = bytes.len().min(size as usize - self.partial.len());
            self.partial.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.partial.len() != size as usize {
                continue;
            }
            let body = &self.partial[header..];
            if &kind == b"moov" {
                result = metadata(&self.partial);
                self.tracks = boxes(body)
                    .filter(|(k, _)| k == b"trak")
                    .take(32)
                    .filter_map(|(_, track)| track_info(body, track))
                    .collect();
            } else {
                self.pending = boxes(body)
                    .filter(|(k, _)| k == b"traf")
                    .take(32)
                    .filter_map(|(_, frag)| {
                        let id = word(child(frag, b"tfhd")?, 4)?;
                        self.tracks.iter().find(|t| t.id == id)?.span(frag)
                    })
                    .collect();
            }
            self.partial.clear();
        }
        result
    }

    // Duration validation uses all tracks, including samples outside
    // the intersection exposed by SourceBuffer.buffered.
    pub(super) fn duration_limits(&self) -> (f64, f64) {
        self.tracks
            .iter()
            .fold((0_f64, 0_f64), |(latest, end), track| {
                let ranges = &track.ranges;
                let track_end = ranges
                    .len()
                    .checked_sub(1)
                    .and_then(|i| ranges.end(i).ok())
                    .unwrap_or(0.);
                (latest.max(track.last_presentation), end.max(track_end))
            })
    }

    pub(super) fn buffered(&self, ended: bool) -> Option<TimeRangesContainer> {
        intersect(
            self.tracks
                .iter()
                .map(|track| track.ranges.clone())
                .collect(),
            ended,
        )
    }
}

pub(super) fn intersect(
    mut tracks: Vec<TimeRangesContainer>,
    ended: bool,
) -> Option<TimeRangesContainer> {
    let max_end = tracks
        .iter()
        .filter_map(|r| r.end(r.len().checked_sub(1)?).ok())
        .fold(0., f64::max);
    let mut result = TimeRangesContainer::default();
    let _ = result.add(0., max_end);
    if tracks.is_empty() {
        return None;
    }
    for track in &mut tracks {
        if ended && !track.is_empty() {
            let _ = track.add(track.end(track.len() - 1).ok()?, max_end);
        }
        let mut next = TimeRangesContainer::default();
        let (mut i, mut j) = (0, 0);
        while i < result.len() && j < track.len() {
            let start = result.start(i).ok()?.max(track.start(j).ok()?);
            let a = result.end(i).ok()?;
            let b = track.end(j).ok()?;
            if start < a.min(b) {
                let _ = next.add(start, a.min(b));
            }
            if a < b {
                i += 1;
            } else {
                j += 1;
            }
        }
        result = next;
    }
    Some(result)
}
