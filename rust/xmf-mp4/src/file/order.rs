//! The order of the packets of several tracks.

use super::Track;
use crate::index::{Sample, SampleCursor, SampleIndex};

/// How far apart the packets of the tracks can be while they are in the order of the file.
const MAX_DISTANCE_NS: i64 = 1_000_000_000;

/// Which packet of a track is next, and what its times are.
#[derive(Debug, Clone)]
pub(super) struct Position {
    cursor: SampleCursor,
    /// The next sample, which is no longer in the cursor, and when it is decoded in nanoseconds.
    pub(super) next: Option<(Sample, i64)>,
    /// What to add to the time of a sample to get when it is decoded, and when it is shown.
    decode_shift: i64,
    pub(super) presentation_shift: i64,
    pub(super) is_disabled: bool,
}

impl Position {
    /// `shift` is what the edit list and the start of the track add to the times.
    pub(super) fn new(index: &SampleIndex, shift: i64) -> Self {
        Self {
            cursor: SampleCursor::default(),
            next: None,
            // Offsets can be negative. Everything is then decoded a little earlier.
            decode_shift: shift.saturating_add(index.lowest_offset().into()),
            presentation_shift: shift,
            is_disabled: false,
        }
    }

    /// Returns the next sample, and when it is decoded in nanoseconds.
    pub(super) fn peek(&mut self, track: &Track, index: &SampleIndex) -> Option<(Sample, i64)> {
        if self.is_disabled {
            return None;
        }
        if self.next.is_none() {
            let sample = self.cursor.next(index)?;
            self.next = Some((sample, track.to_ns(self.decode_time(&sample))));
        }
        self.next
    }

    pub(super) fn decode_time(&self, sample: &Sample) -> i64 {
        let time = i64::try_from(sample.time).unwrap_or(i64::MAX);
        time.saturating_add(self.decode_shift)
    }

    pub(super) fn presentation_time(&self, sample: &Sample) -> i64 {
        let time = i64::try_from(sample.time).unwrap_or(i64::MAX);
        time.saturating_add(self.presentation_shift)
            .saturating_add(sample.composition_offset.into())
    }

    fn presentation_time_at(&self, index: &SampleIndex, position: u32) -> Option<i64> {
        let sample = SampleCursor::at(index, position).next(index)?;
        Some(self.presentation_time(&sample))
    }

    /// Returns the last key frame that is shown at `time` or before, or the first one, and when it is shown.
    pub(super) fn find_keyframe(&self, index: &SampleIndex, time: i64) -> Option<(u32, i64)> {
        /// The order of decoding is only different for a few packets.
        const MAX_STEPS: usize = 16;

        let target = u64::try_from(time.saturating_sub(self.decode_shift)).unwrap_or(0);
        let mut position = index.find_keyframe(target)?;
        let mut shown = self.presentation_time_at(index, position)?;
        for _ in 0..MAX_STEPS {
            if shown <= time {
                break;
            }
            let Some(previous) = index.find_other_keyframe(position, true) else {
                break;
            };
            position = previous;
            shown = self.presentation_time_at(index, position)?;
        }
        Some((position, shown))
    }

    /// Returns when the first key frame that is decoded at `time_ns` or later is decoded.
    pub(super) fn next_keyframe(&self, track: &Track, index: &SampleIndex, time_ns: i64) -> Option<i64> {
        let mut cursor = self.cursor.clone();
        let next = self.next.map(|(sample, _)| sample);
        let samples = next.into_iter().chain(std::iter::from_fn(|| cursor.next(index)));
        let keyframes = samples.filter(|sample| sample.is_keyframe);
        let mut times = keyframes.map(|sample| track.to_ns(self.decode_time(&sample)));
        times.find(|found_ns| *found_ns >= time_ns)
    }

    pub(super) fn move_to(&mut self, index: &SampleIndex, position: u32) {
        self.cursor = SampleCursor::at(index, position);
        self.next = None;
    }
}

/// Returns the track whose packet is next, which is then in [`Position::next`].
///
/// Packets are in the order of the file as long as the tracks are close to each other: this is the fastest one to read. Otherwise,
/// they are in the order in which they are decoded.
pub(super) fn next_track<'a>(
    tracks: impl Iterator<Item = (&'a Track, &'a SampleIndex)>,
    positions: &mut [Position],
) -> Option<usize> {
    let mut earliest_ns = i64::MAX;
    for ((track, index), position) in tracks.zip(positions.iter_mut()) {
        if let Some((_, time_ns)) = position.peek(track, index) {
            earliest_ns = earliest_ns.min(time_ns);
        }
    }
    let limit_ns = earliest_ns.saturating_add(MAX_DISTANCE_NS);
    let waiting = positions.iter().enumerate().filter_map(|(track, position)| {
        let (sample, time_ns) = position.next.filter(|_| !position.is_disabled)?;
        (time_ns <= limit_ns).then_some((sample.offset, track))
    });
    waiting.min().map(|(_, track)| track)
}
