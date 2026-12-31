//! Tells how long the packets of sound last.

use crate::header::Track;
use crate::opus;

/// What a packet lasts until the times tell it. This is what nearly all encoders use.
const USUAL_NS: u64 = 20_000_000;

/// Durations that a packet of Opus can have, in units of 2.5 ms.
const DURATIONS: [u64; 9] = [1, 2, 4, 8, 16, 24, 32, 40, 48];
const UNIT_NS: u64 = 2_500_000;

/// Reads the durations of the packets of an Opus track, in the order of the file.
///
/// A packet starts with its duration, but this cannot be read when it is encrypted. The time from one to the next then tells it,
/// since they all have the same duration in nearly all the files.
#[derive(Debug, Clone)]
pub(super) struct SoundClock {
    is_encrypted: bool,
    /// Time of the last packets, and how many have it.
    last: Option<(u64, u64)>,
    /// Duration that the last step gives.
    step_ns: Option<u64>,
    duration_ns: u64,
}

impl SoundClock {
    pub(super) fn new(track: &Track) -> Self {
        Self {
            is_encrypted: track.encryption.is_some(),
            last: None,
            step_ns: None,
            duration_ns: USUAL_NS,
        }
    }

    /// Returns the duration of the next packet, whose first bytes are `start`.
    pub(super) fn duration_ns(&mut self, time_ns: u64, start: &[u8]) -> u64 {
        if !self.is_encrypted {
            return opus::packet_duration_ns(start).unwrap_or(0);
        }
        match &mut self.last {
            // They come from the same block, which only has the time of the first one.
            Some((last_ns, count)) if *last_ns >= time_ns => *count += 1,
            Some((last_ns, count)) => {
                let step_ns = to_duration((time_ns - *last_ns) / *count);
                // One step that is different is a hole in the sound.
                if self.step_ns.is_none() || self.step_ns == step_ns {
                    self.duration_ns = step_ns.unwrap_or(self.duration_ns);
                }
                self.step_ns = step_ns;
                self.last = Some((time_ns, 1));
            }
            None => self.last = Some((time_ns, 1)),
        }
        self.duration_ns
    }
}

/// Returns the duration that is the nearest to a step, whose ends are usually rounded to 1 ms. A longer step is a hole.
fn to_duration(step_ns: u64) -> Option<u64> {
    const LONGEST_NS: u64 = 48 * UNIT_NS;

    let durations = DURATIONS.map(|units| units * UNIT_NS);
    let is_possible = step_ns <= LONGEST_NS + UNIT_NS;
    let nearest = durations.into_iter().min_by_key(|duration| duration.abs_diff(step_ns));
    nearest.filter(|_| is_possible)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CodecId, Encryption};

    const MS: u64 = 1_000_000;

    fn durations(times_ms: &[u64]) -> Vec<u64> {
        let mut track = Track::audio(CodecId::Opus, 48_000.0, 2);
        track.encryption = Some(Encryption::new(*b"id"));
        let mut clock = SoundClock::new(&track);
        let to_duration = |time: &u64| clock.duration_ns(time * MS, &[1]) / 1_000;
        times_ms.iter().map(to_duration).collect()
    }

    #[test]
    fn times_tell_the_duration_of_encrypted_packets() {
        assert_eq!(durations(&[0, 20, 40]), [20_000; 3]);
        assert_eq!(durations(&[7, 67, 127]), [20_000, 60_000, 60_000]);
        assert_eq!(durations(&[0, 3, 5, 8, 10]), [20_000, 2_500, 2_500, 2_500, 2_500]);
        assert_eq!(durations(&[0, 5, 10, 15]), [20_000, 5_000, 5_000, 5_000]);
        // Holes.
        assert_eq!(durations(&[0, 10, 20, 65, 75, 85, 500, 510]), {
            [20_000, 10_000, 10_000, 10_000, 10_000, 10_000, 10_000, 10_000]
        });
        // Another duration.
        assert_eq!(durations(&[0, 10, 20, 60, 100])[2..], [10_000, 10_000, 40_000]);
        // Three packets in each block.
        let times = [0, 0, 0, 60, 60, 60, 120, 120, 120];
        assert_eq!(durations(&times), [20_000; 9]);
    }

    #[test]
    fn clear_packets_tell_their_duration() {
        let mut clock = SoundClock::new(&Track::audio(CodecId::Opus, 48_000.0, 2));
        assert_eq!(clock.duration_ns(0, &[31 << 3]), 20 * MS);
        assert_eq!(clock.duration_ns(0, &[]), 0);
    }
}
