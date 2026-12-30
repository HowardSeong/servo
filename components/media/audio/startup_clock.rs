/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::time::{Duration, Instant};

/// Limit the initial queue to 250 ms of actual rendered audio. Production
/// stays sample-paced even if the device takes much longer to initialize.
#[derive(Default)]
pub(crate) struct StartupClock {
    origin: Option<(Instant, u64)>,
    finished: bool,
}

impl StartupClock {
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
        if (frame > 0 && !full) || frame as f64 / sample_rate as f64 >= 0.250 {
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
