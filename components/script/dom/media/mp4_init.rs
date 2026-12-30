/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Read finite movie metadata before the decoder receives any media samples.
//! Only inspect complete, bounded boxes. Leave all sample parsing to the player.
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
