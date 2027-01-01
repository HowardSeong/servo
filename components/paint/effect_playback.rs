/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Shows animations of transforms and opacities without any help from script, which has sent
//! their values for the near future.

use paint_api::{EffectPlayback, EffectUpdate};
use servo_base::cross_process_instant::CrossProcessInstant;
use webrender_api::units::LayoutTransform;

/// How long before the last value script is asked for a new frame again, in seconds.
const RENEWAL_TIME: f64 = 0.05;

pub(crate) fn elapsed(playback: &EffectPlayback, now: CrossProcessInstant) -> f64 {
    (now - playback.start).as_seconds_f64()
}

/// Whether script still does not have to be asked for a new frame.
pub(crate) fn is_self_sufficient(playback: &EffectPlayback, elapsed: f64) -> bool {
    elapsed + RENEWAL_TIME < length(playback)
}

fn length(playback: &EffectPlayback) -> f64 {
    playback.count.saturating_sub(1) as f64 * playback.interval
}

/// The values of all boxes at the given time. After the end, they keep their last value.
pub(crate) fn sample(playback: &EffectPlayback, elapsed: f64) -> Vec<EffectUpdate> {
    let position = (elapsed / playback.interval)
        .clamp(0., playback.count.saturating_sub(1) as f64);
    let index = position as usize;
    let fraction = (position - index as f64) as f32;
    playback
        .tracks
        .iter()
        .map(|track| EffectUpdate {
            key: track.key,
            transform: track.node.zip(interpolate(
                &track.transforms,
                index,
                fraction,
                mix_transforms,
            )),
            opacity: interpolate(&track.opacities, index, fraction, mix),
        })
        .collect()
}

fn interpolate<T: Copy>(
    values: &[T],
    index: usize,
    fraction: f32,
    mix: impl Fn(T, T, f32) -> T,
) -> Option<T> {
    let first = *values.get(index)?;
    Some(match values.get(index + 1) {
        Some(second) if fraction > 0. => mix(first, *second, fraction),
        _ => first,
    })
}

fn mix(first: f32, second: f32, fraction: f32) -> f32 {
    first + (second - first) * fraction
}

fn mix_transforms(
    first: LayoutTransform,
    second: LayoutTransform,
    fraction: f32,
) -> LayoutTransform {
    let (first, second) = (first.to_array(), second.to_array());
    LayoutTransform::from_array(std::array::from_fn(|index| {
        mix(first[index], second[index], fraction)
    }))
}

#[cfg(test)]
mod tests {
    use paint_api::EffectTrack;
    use servo_base::id::ScrollTreeNodeId;

    use super::*;

    #[test]
    fn samples_between_values_and_keeps_the_last_one() {
        let playback = EffectPlayback {
            start: CrossProcessInstant::epoch(),
            interval: 0.1,
            count: 3,
            tracks: vec![EffectTrack {
                key: 7,
                node: Some(ScrollTreeNodeId { index: 2 }),
                transforms: [0., 10., 40.]
                    .map(|x| LayoutTransform::translation(x, 0., 0.))
                    .to_vec(),
                opacities: Vec::new(),
            }],
        };
        let position = |elapsed| {
            let updates = sample(&playback, elapsed);
            assert_eq!(updates[0].opacity, None);
            updates[0].transform.unwrap().1.m41
        };
        for (elapsed, expected) in [(0., 0.), (0.05, 5.), (0.1, 10.), (0.15, 25.), (0.9, 40.)] {
            assert!((position(elapsed) - expected).abs() < 0.01);
        }
        assert!(is_self_sufficient(&playback, 0.14));
        assert!(!is_self_sufficient(&playback, 0.16));
    }
}
