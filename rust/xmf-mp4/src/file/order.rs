//! The order of the packets of several tracks.

use super::timeline::Timeline;
use super::Track;
use crate::index::{Sample, SampleCursor, SampleIndex};

/// How far apart the packets of the tracks can be while they are in the order of the file.
const MAX_DISTANCE_NS: i64 = 1_000_000_000;

/// Which packet of a track is next, and what its times are.
#[derive(Debug, Clone)]
pub(super) struct Position {
    cursor: SampleCursor,
    /// The next packet, which is no longer in the cursor.
    pub(super) next: Option<NextPacket>,
    pub(super) timeline: Timeline,
    /// Offsets can be negative. Everything is then decoded a little earlier.
    lowest_offset: i64,
    /// When the last packet was decoded, in units of the track.
    last_time: i64,
    pub(super) is_disabled: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct NextPacket {
    pub(super) sample: Sample,
    /// Its position in the track.
    pub(super) number: u32,
    /// When it is decoded, in units of the track.
    pub(super) decode_time: i64,
    /// The same, in nanoseconds.
    pub(super) time_ns: i64,
}

/// Returns when a sample is shown, without the edit list.
fn shown_at(sample: &Sample) -> i64 {
    let time = i64::try_from(sample.time).unwrap_or(i64::MAX);
    time.saturating_add(sample.composition_offset.into())
}

fn shown_at_position(index: &SampleIndex, position: u32) -> Option<i64> {
    let sample = SampleCursor::at(index, position).next(index)?;
    Some(shown_at(&sample))
}

impl Position {
    pub(super) fn new(index: &SampleIndex, timeline: Timeline) -> Self {
        Self {
            cursor: SampleCursor::default(),
            next: None,
            timeline,
            lowest_offset: index.lowest_offset().into(),
            last_time: i64::MIN,
            is_disabled: false,
        }
    }

    pub(super) fn peek(&mut self, track: &Track, index: &SampleIndex) -> Option<NextPacket> {
        if self.is_disabled {
            return None;
        }
        if self.next.is_none() {
            let number = self.cursor.position();
            let sample = self.cursor.next(index)?;
            // What an edit list hides can have times that go back.
            let decode_time = self.decode_time(&sample).max(self.last_time);
            self.last_time = decode_time;
            self.next = Some(NextPacket {
                sample,
                number,
                decode_time,
                time_ns: track.to_ns(decode_time),
            });
        }
        self.next
    }

    fn decode_time(&self, sample: &Sample) -> i64 {
        let time = i64::try_from(sample.time).unwrap_or(i64::MAX);
        time.saturating_add(self.timeline.shift_at(shown_at(sample)))
            .saturating_add(self.lowest_offset)
    }

    pub(super) fn presentation_time(&self, sample: &Sample) -> i64 {
        self.timeline.played_at(shown_at(sample))
    }

    pub(super) fn is_hidden(&self, sample: &Sample) -> bool {
        self.timeline.is_hidden(shown_at(sample), sample.duration)
    }

    /// Returns the last key frame that is shown at `time` or before, or the first one, and when it is shown.
    pub(super) fn find_keyframe(&self, index: &SampleIndex, time: i64) -> Option<(u32, i64)> {
        let (position, shown) = self.find_keyframe_in_track(index, self.timeline.time_of(time))?;
        Some((position, self.timeline.played_at(shown)))
    }

    /// Like [`find_keyframe`](Self::find_keyframe), without the edit list.
    pub(super) fn find_keyframe_in_track(&self, index: &SampleIndex, time: i64) -> Option<(u32, i64)> {
        /// The order of decoding is only different for a few packets.
        const MAX_STEPS: usize = 16;

        let target = u64::try_from(time.saturating_sub(self.lowest_offset)).unwrap_or(0);
        let mut position = index.find_keyframe(target)?;
        let mut shown = shown_at_position(index, position)?;
        for _ in 0..MAX_STEPS {
            if shown <= time {
                break;
            }
            let Some(previous) = index.find_other_keyframe(position, true) else {
                break;
            };
            position = previous;
            shown = shown_at_position(index, position)?;
        }
        Some((position, shown))
    }

    /// Returns when the first key frame that is decoded at `time_ns` or later is decoded.
    pub(super) fn next_keyframe(&self, track: &Track, index: &SampleIndex, time_ns: i64) -> Option<i64> {
        let mut cursor = self.cursor.clone();
        let next = self.next.map(|next| next.sample);
        let samples = next.into_iter().chain(std::iter::from_fn(|| cursor.next(index)));
        let keyframes = samples.filter(|sample| sample.is_keyframe);
        let mut times = keyframes.map(|sample| track.to_ns(self.decode_time(&sample)));
        times.find(|found_ns| *found_ns >= time_ns)
    }

    pub(super) fn move_to(&mut self, index: &SampleIndex, position: u32) {
        self.cursor = SampleCursor::at(index, position);
        self.next = None;
        self.last_time = i64::MIN;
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
        if let Some(next) = position.peek(track, index) {
            earliest_ns = earliest_ns.min(next.time_ns);
        }
    }
    let limit_ns = earliest_ns.saturating_add(MAX_DISTANCE_NS);
    let waiting = positions.iter().enumerate().filter_map(|(track, position)| {
        let next = position.next.filter(|_| !position.is_disabled)?;
        (next.time_ns <= limit_ns).then_some((next.sample.offset, track))
    });
    waiting.min().map(|(_, track)| track)
}
