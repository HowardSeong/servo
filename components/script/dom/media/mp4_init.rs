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
    discard_payload: bool,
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
    video: bool,
    default_size: u32,
    default_flags: u32,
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
    let defaults = child(movie, b"mvex")
        .and_then(|ext| {
            boxes(ext)
                .find(|(kind, data)| kind == b"trex" && word(data, 4) == Some(id))
                .map(|(_, data)| data)
        })
        .unwrap_or_default();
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
        video: child(media, b"hdlr")?.get(8..12)? == b"vide",
        default_size: word(defaults, 16).unwrap_or(0),
        default_flags: word(defaults, 20).unwrap_or(0),
        default_duration: word(defaults, 12).unwrap_or(0),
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

#[derive(Clone, Copy)]
pub(super) struct AppendWindow {
    pub offset: f64,
    pub sequence: bool,
    pub group_start: Option<f64>,
    pub start: f64,
    pub end: f64,
}

impl AppendWindow {
    fn active(self) -> bool {
        self.offset != 0. || self.start != 0. || self.end.is_finite()
    }
}

// Keep moof and mdat byte positions stable. A retained run starts at the
// first decodable sample in the window. Skip the excluded payload via
// trun.data_offset so the decoder sees exactly the samples we index.
fn box_body(data: &[u8], tag: &[u8; 4]) -> Option<std::ops::Range<usize>> {
    let body = child(data, tag)?;
    let start = body.as_ptr() as usize - data.as_ptr() as usize;
    Some(start..start + body.len())
}

impl Track {
    fn edit_run(&self, traf: &mut [u8], window: AppendWindow) -> Option<bool> {
        let header = child(traf, b"tfhd")?;
        let fields = word(header, 0)?;
        let mut at = 8 + usize::from(fields & 1 != 0) * 8 + usize::from(fields & 2 != 0) * 4;
        let mut field = |bit, fallback| {
            if fields & bit == 0u32 {
                Some(fallback)
            } else {
                at += 4;
                word(header, at - 4)
            }
        };
        let duration = field(8u32, self.default_duration)?;
        let size = field(16u32, self.default_size)?;
        let flags = field(32u32, self.default_flags)?;
        let time_range = box_body(traf, b"tfdt")?;
        let time = &traf[time_range.clone()];
        let shift = (window.offset * self.scale).round();
        let base = (ticks(time, 4)? as i128).checked_add(shift as i128)?;
        let wide = time[0] == 1;
        if boxes(traf).filter(|(kind, _)| kind == b"trun").count() != 1 {
            return None;
        }
        let run_range = box_body(traf, b"trun")?;
        let run = &mut traf[run_range];
        let bits = word(run, 0)?;
        let count = word(run, 4)? as usize;
        let stride = (bits & 0xf00).count_ones() as usize * 4;
        let first = 8 + usize::from(bits & 1 != 0) * 4;
        let entries = first + usize::from(bits & 4 != 0) * 4;
        if count > 262144 || entries + count * stride > run.len() {
            return None;
        }
        let mut decode = base;
        let mut skipped = 0_u64;
        let mut begin = None;
        let mut limit = count;
        for i in 0..count {
            let mut pos = entries + i * stride;
            let mut read = |bit, fallback| {
                if bits & bit == 0u32 {
                    Some(fallback)
                } else {
                    pos += 4;
                    word(run, pos - 4)
                }
            };
            let length = read(0x100u32, duration)? as i128;
            let bytes = read(0x200u32, size)?;
            let sample_flags = read(0x400u32, flags)?;
            let composition = read(0x800u32, 0)?;
            let composition = if run[0] == 1 {
                composition as i32 as i128
            } else {
                composition as i128
            };
            let pts = decode.checked_add(composition)?;
            let start = pts as f64 / self.scale + self.shift;
            let end = pts.checked_add(length)? as f64 / self.scale + self.shift;
            let sync = if i == 0 && bits & 4 != 0 {
                word(run, first)?
            } else {
                sample_flags
            };
            if start >= window.start
                && end <= window.end + window.end.abs() * f64::EPSILON
                && (decode >= 0 || bits & 0x800 != 0)
            {
                if begin.is_none() && (!self.video || sync & 0x10000 == 0) {
                    begin = Some((i, decode, sync));
                }
            } else if begin.is_some() {
                limit = i;
                break;
            }
            if begin.is_none() {
                skipped += u64::from(bytes);
            }
            decode = decode.checked_add(length)?;
        }
        let Some((index, decode, sync)) = begin else {
            return Some(false);
        };
        if index > 0 {
            if bits & 1 == 0 || skipped == 0 {
                return None;
            }
            let offset = i64::from(word(run, 8)? as i32) + i64::try_from(skipped).ok()?;
            run[8..12].copy_from_slice(&i32::try_from(offset).ok()?.to_be_bytes());
            if bits & 4 != 0 {
                run[first..first + 4].copy_from_slice(&sync.to_be_bytes());
            }
            run.copy_within(entries + index * stride..entries + limit * stride, entries);
        }
        run[4..8].copy_from_slice(&((limit - index) as u32).to_be_bytes());
        // tfdt is unsigned. For B frames with pre-roll before time zero,
        // move the negative decode origin into signed composition offsets.
        if decode < 0 {
            for i in 0..limit - index {
                let pos = entries + (i + 1) * stride - 4;
                let raw = word(run, pos)?;
                let offset = if run[0] == 1 {
                    raw as i32 as i128
                } else {
                    raw as i128
                };
                let adjusted = i32::try_from(offset.checked_add(decode)?).ok()?;
                run[pos..pos + 4].copy_from_slice(&adjusted.to_be_bytes());
            }
            run[0] = 1;
        }
        let decode = u64::try_from(decode.max(0)).ok()?;
        let time = &mut traf[time_range];
        if wide {
            time[4..12].copy_from_slice(&decode.to_be_bytes());
        } else {
            time[4..8].copy_from_slice(&u32::try_from(decode).ok()?.to_be_bytes());
        }
        Some(true)
    }
}

fn edit_fragment(data: &mut [u8], tracks: &[Track], window: AppendWindow) -> Option<bool> {
    let mut retained = false;
    let mut rest = data;
    while !rest.is_empty() {
        let size = word(rest, 0)? as usize;
        if size < 8 || size > rest.len() {
            return None;
        }
        let (item, next) = rest.split_at_mut(size);
        rest = next;
        if &item[4..8] != b"traf" {
            continue;
        }
        let id = word(child(&item[8..], b"tfhd")?, 4)?;
        let track = tracks.iter().find(|t| t.id == id)?;
        if track.edit_run(&mut item[8..], window)? {
            retained = true;
        } else {
            item[4..8].copy_from_slice(b"free");
        }
    }
    Some(retained)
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
        self.discard_payload = false;
    }

    // Only retain header boxes. Skip mdat payload across append boundaries
    // and publish the corresponding timestamps once the whole box has arrived.
    pub(super) fn append(
        &mut self,
        mut output: Vec<u8>,
        window: &mut AppendWindow,
    ) -> Option<(Vec<u8>, Option<Metadata>)> {
        // Edit in the incoming allocation. Only a header split across
        // appendBuffer calls needs to be joined with the next chunk.
        if !self.partial.is_empty() {
            self.partial.append(&mut output);
            output = std::mem::take(&mut self.partial);
        }
        let mut cursor = 0;
        let mut result = None;
        while cursor < output.len() {
            let bytes = &mut output[cursor..];
            if self.skip > 0 {
                let n = self.skip.min(bytes.len() as u64);
                cursor += n as usize;
                self.skip -= n;
                if self.skip == 0 && self.in_mdat {
                    for span in self.pending.drain(..) {
                        if let Some(track) = self.tracks.iter_mut().find(|t| t.id == span.id) {
                            track.last_presentation =
                                track.last_presentation.max(span.last_presentation);
                            // Frame grids for adjacent sequence groups can
                            // differ by less than one audio packet.
                            let mut start = span.start;
                            if window.sequence
                                && !track.video
                                && let Some(i) = track.ranges.len().checked_sub(1)
                                && let Ok(end) = track.ranges.end(i)
                                && start > end
                                && start - end <= span.end - span.last_presentation
                            {
                                start = end;
                            }
                            let _ = track.ranges.add(start, span.end);
                        }
                    }
                }
                continue;
            }
            let header = if word(bytes, 0) == Some(1) { 16 } else { 8 };
            if bytes.len() < header {
                self.partial = output.split_off(cursor);
                break;
            }
            let size = if header == 16 {
                u64::from_be_bytes(number(bytes, 8)?)
            } else {
                u64::from(word(bytes, 0)?)
            };
            if size < header as u64 {
                self.skip = u64::MAX;
                break;
            }
            let kind: [u8; 4] = number(bytes, 4)?;
            if !matches!(&kind, b"moov" | b"moof") || size > 4 * 1024 * 1024 {
                // Never expose a discarded fragment as unassociated sample data.
                if &kind == b"mdat" && self.discard_payload {
                    bytes[4..8].copy_from_slice(b"free");
                    self.discard_payload = false;
                }
                self.skip = size - header as u64;
                self.in_mdat = &kind == b"mdat";
                cursor += header;
                continue;
            }
            if bytes.len() < size as usize {
                self.partial = output.split_off(cursor);
                break;
            }
            let atom = &mut bytes[..size as usize];
            cursor += atom.len();
            self.discard_payload = false;
            if &kind == b"moof" && window.sequence {
                // All tracks in one fragment share the same origin. Preserve
                // inter-track skew and only realign on a new coded frame group.
                let mut first = f64::INFINITY;
                let mut contiguous = true;
                for (_, frag) in boxes(&atom[header..]).filter(|(k, _)| k == b"traf") {
                    let id = word(child(frag, b"tfhd")?, 4)?;
                    let track = self.tracks.iter().find(|track| track.id == id)?;
                    let span = track.span(frag)?;
                    first = first.min(span.start);
                    let end = track
                        .ranges
                        .len()
                        .checked_sub(1)
                        .and_then(|i| track.ranges.end(i).ok());
                    contiguous &= end.is_some_and(|end| {
                        (span.start + window.offset - end).abs() <= 1. / track.scale
                    });
                }
                if first.is_finite() && (!contiguous || window.group_start.is_some()) {
                    let origin = window
                        .group_start
                        .take()
                        .unwrap_or_else(|| self.duration_limits().1);
                    window.offset = origin - first;
                }
            }
            if &kind == b"moof"
                && window.active()
                && !edit_fragment(&mut atom[header..], &self.tracks, *window)?
            {
                atom[4..8].copy_from_slice(b"free");
                self.discard_payload = true;
            }
            let body = &atom[header..];
            if &kind == b"moov" {
                result = metadata(atom);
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
        }
        Some((output, result))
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
