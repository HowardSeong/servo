/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::time::{Duration, Instant};

use crate::block::{Chunk, FRAMES_PER_BLOCK};

/// Limit the initial queue to 250 ms of actual rendered audio. Production
/// stays sample-paced even if the device takes much longer to initialize.
#[derive(Default)]
pub(crate) struct StartupClock {
    origin: Option<(Instant, u64)>,
    finished: bool,
    skipped_frames: u64,
    audible: bool,
}

impl StartupClock {
    /// Always prime the device. Until the first nonzero output, avoid
    /// queuing redundant silent buffers behind the one already pending.
    /// Stream destinations have already consumed this graph quantum.
    pub(crate) fn skip_leading_silence(&mut self, output: &Chunk, full: bool) -> bool {
        if self.finished || self.audible {
            return false;
        }
        self.audible = output.blocks.iter().any(|block| {
            !block.is_silence()
                && (0..block.chan_count())
                    .any(|channel| block.data_chan(channel).iter().any(|sample| *sample != 0.0))
        });
        if full && !self.audible {
            self.skipped_frames += FRAMES_PER_BLOCK.0;
            return true;
        }
        false
    }

    pub(crate) fn next_deadline(
        &mut self,
        frame: u64,
        sample_rate: f32,
        suspended: bool,
        full: bool,
    ) -> Option<Instant> {
        if self.finished {
            return None;
        }
        if suspended {
            self.origin = None;
            return None;
        }
        if (frame > 0 && !full)
            || frame.saturating_sub(self.skipped_frames) as f64 / sample_rate as f64 >= 0.250
        {
            self.finished = true;
            return None;
        }
        let (origin, initial) = *self.origin.get_or_insert_with(|| (Instant::now(), frame));
        full.then(|| {
            origin + Duration::from_secs_f64((frame - initial) as f64 / sample_rate as f64)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_leading_silence_is_coalesced_before_the_device_starts() {
        let mut clock = StartupClock::default();
        let silence = Chunk::explicit_silence();
        assert!(!clock.skip_leading_silence(&silence, false));
        for quantum in 1..300 {
            assert!(
                clock
                    .next_deadline(quantum * 128, 48000., false, true)
                    .is_some()
            );
            assert!(clock.skip_leading_silence(&silence, true));
        }
        let mut audible = Chunk::explicit_silence();
        audible.blocks[0].data_chan_mut(0)[0] = 0.1;
        assert!(!clock.skip_leading_silence(&audible, true));
        assert!(!clock.skip_leading_silence(&silence, true));
        assert_eq!(clock.next_deadline(400 * 128, 48000., false, true), None);
    }

    #[test]
    fn preserves_the_last_sample_of_the_right_channel_and_all_following_silence() {
        let mut output = Chunk::new(crate::block::Block::for_channels_explicit(2));
        output.blocks[0].data_chan_mut(1)[127] = f32::MIN_POSITIVE;
        let mut clock = StartupClock::default();
        assert!(!clock.skip_leading_silence(&output, false));
        assert!(!clock.skip_leading_silence(&Chunk::explicit_silence(), true));
    }

    #[test]
    fn delayed_device_retains_the_queue_bound_at_both_sample_rates() {
        for rate in [44100, 48000] {
            let mut clock = StartupClock::default();
            let silence = Chunk::new(crate::block::Block::default());
            assert!(!clock.skip_leading_silence(&silence, false));
            for _ in 0..300 {
                assert!(clock.skip_leading_silence(&silence, true));
            }
            let limit = (rate / 4_u64).div_ceil(128);
            let mut tone = Chunk::explicit_silence();
            tone.blocks[0].data_chan_mut(0)[1] = -0.01;
            for queued in 1..limit {
                let frame = (300 + queued) * 128;
                assert!(
                    clock
                        .next_deadline(frame, rate as f32, false, true)
                        .is_some()
                );
                assert!(!clock.skip_leading_silence(&tone, true));
            }
            assert_eq!(
                clock.next_deadline((300 + limit) * 128, rate as f32, false, true),
                None
            );
        }
    }

    #[test]
    fn follows_sample_positions_until_device_drains() {
        let mut clock = StartupClock::default();
        assert_eq!(clock.next_deadline(0, 44100., true, false), None);
        assert_eq!(clock.next_deadline(0, 44100., false, false), None);
        let start = clock.origin.unwrap().0;
        for quantum in 1..80 {
            let frames = quantum * 128;
            let due = clock.next_deadline(frames, 44100., false, true).unwrap();
            assert_eq!(due - start, Duration::from_secs_f64(frames as f64 / 44100.));
        }
        assert_eq!(clock.next_deadline(10240, 44100., false, false), None);
        assert_eq!(clock.next_deadline(10368, 44100., false, true), None);
        assert!(!clock.skip_leading_silence(&Chunk::explicit_silence(), true));
    }

    #[test]
    fn pause_does_not_accumulate_credit_or_extend_queue_limit() {
        let mut clock = StartupClock::default();
        clock.next_deadline(0, 48000., false, false);
        assert_eq!(clock.next_deadline(128, 48000., true, true), None);
        let resumed = clock.next_deadline(128, 48000., false, true).unwrap();
        assert_eq!(
            clock.next_deadline(256, 48000., false, true).unwrap() - resumed,
            Duration::from_secs_f64(128. / 48000.)
        );
        assert_eq!(clock.next_deadline(12032, 48000., false, true), None);
    }
}
