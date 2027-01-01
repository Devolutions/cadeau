//! How the times of the packets become those of the movie: what an edit list tells.

use super::Edit;
use crate::movie::rescale;

/// Normal speed, in an edit list.
pub(super) const NORMAL_SPEED: u32 = 1 << 16;

/// The parts of an edit list that play something, in units of the track.
///
/// Most files have a single one. Those that were joined or cut can have others.
#[derive(Debug, Clone)]
pub(super) struct Timeline {
    /// In the order of their times. There is at least one.
    parts: Vec<Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Part {
    /// What is played, in the times of the packets.
    start: i64,
    end: i64,
    /// What to add to the time of a packet to get when it is played.
    shift: i64,
}

fn to_signed(time: u64) -> i64 {
    i64::try_from(time).unwrap_or(i64::MAX)
}

impl Timeline {
    /// `first_time` is when the first packet of the index is, whose time is zero. `is_open` tells that the durations of the edit list are not known, as
    /// in a file with fragments.
    pub(super) fn new(edits: &[Edit], movie_timescale: u32, timescale: u32, first_time: u64, is_open: bool) -> Self {
        let first_time = to_signed(first_time);
        let to_track = |time| match movie_timescale {
            0 => 0,
            _ => to_signed(rescale(time, movie_timescale, timescale)),
        };
        let mut parts: Vec<Part> = Vec::new();
        let mut played = 0u64;
        for (position, edit) in edits.iter().enumerate() {
            let time = played;
            played = played.saturating_add(edit.duration);
            let Some(media_time) = edit.media_time.map(to_signed) else {
                continue;
            };
            let is_last = position + 1 == edits.len();
            let is_endless = edit.duration == 0 || movie_timescale == 0 || (is_last && is_open);
            let start = media_time.saturating_sub(first_time);
            let part = Part {
                start,
                end: if is_endless {
                    i64::MAX
                } else {
                    start.saturating_add(to_track(edit.duration))
                },
                shift: to_track(time).saturating_sub(start),
            };
            let precision = to_track(1).saturating_add(1);
            match parts.last_mut() {
                None => parts.push(part),
                Some(_) if edit.rate != NORMAL_SPEED => break,
                Some(previous) if (previous.shift - part.shift).abs() <= precision => {
                    previous.end = previous.end.max(part.end);
                }
                // Most players only support parts in the order of the packets. Otherwise, a packet would need to have several times, so what
                // was already played is left out.
                Some(previous) if previous.end < part.end => {
                    let start = part.start.max(previous.end);
                    parts.push(Part { start, ..part });
                }
                Some(_) => {}
            }
        }
        if parts.is_empty() {
            parts.push(Part {
                start: first_time.saturating_neg(),
                end: i64::MAX,
                shift: first_time,
            });
        }
        Self { parts }
    }

    /// Returns the part that a packet belongs to. What is between two of them is needed to decode the second one.
    fn part_at(&self, time: i64) -> &Part {
        let next = self.parts.partition_point(|part| part.end <= time);
        &self.parts[next.min(self.parts.len() - 1)]
    }

    /// Returns when something at `time` in the times of the packets is played.
    pub(super) fn played_at(&self, time: i64) -> i64 {
        time.saturating_add(self.shift_at(time))
    }

    /// Returns what to add to `time`, in the times of the packets.
    pub(super) fn shift_at(&self, time: i64) -> i64 {
        self.part_at(time).shift
    }

    /// Returns when the part that has `time`, in the times of the packets, starts to be played.
    pub(super) fn start_of(&self, time: i64) -> i64 {
        let part = self.part_at(time);
        part.start.saturating_add(part.shift)
    }

    /// Returns the time in those of the packets of what is played at `time`.
    pub(super) fn time_of(&self, played: i64) -> i64 {
        let starts_before = |part: &Part| part.start.saturating_add(part.shift) <= played;
        let next = self.parts.partition_point(starts_before);
        let part = &self.parts[next.saturating_sub(1)];
        // A part can be followed by nothing for some time.
        let limit = if next < self.parts.len() { part.end } else { i64::MAX };
        played.saturating_sub(part.shift).min(limit)
    }

    /// Returns whether nothing is played of a packet.
    pub(super) fn is_hidden(&self, time: i64, duration: u32) -> bool {
        let part = self.part_at(time);
        time >= part.end || time.saturating_add(i64::from(duration.max(1))) <= part.start
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(duration: u64, media_time: Option<u64>) -> Edit {
        Edit {
            duration,
            media_time,
            rate: NORMAL_SPEED,
        }
    }

    #[test]
    fn each_part_has_its_own_times() {
        // The movie has 1000 units per second, and the track 8000.
        let edits = [
            edit(100, None),
            edit(1000, Some(80)),
            edit(500, None),
            edit(1000, Some(9000)),
        ];
        let timeline = Timeline::new(&edits, 1000, 8000, 0, false);
        for (time, played, is_hidden) in [
            (0, 720, true),
            (72, 792, true),
            (73, 793, false),
            (80, 800, false),
            (8079, 8799, false),
            // What is between the parts is before the start of the second one.
            (8080, 11_880, true),
            (9000, 12_800, false),
            (16_999, 20_799, false),
            (17_000, 20_800, true),
        ] {
            assert_eq!(timeline.played_at(time), played, "{time}");
            assert_eq!(timeline.is_hidden(time, 8), is_hidden, "{time}");
        }
        for (played, time) in [
            (0, -720),
            (800, 80),
            (8799, 8079),
            (8800, 8080),
            (12_799, 8080),
            (12_800, 9000),
            (99_999, 96_199),
        ] {
            assert_eq!(timeline.time_of(played), time, "{played}");
        }
    }

    #[test]
    fn parts_that_players_do_not_support_are_ignored() {
        let twice = [edit(1000, Some(0)), edit(1000, Some(0))];
        let timeline = Timeline::new(&twice, 1000, 1000, 0, false);
        assert_eq!(timeline.parts.len(), 1);
        // The second half of the second part was not played yet.
        let half = [edit(1000, Some(0)), edit(1000, Some(500))];
        let timeline = Timeline::new(&half, 1000, 1000, 0, false);
        assert_eq!((timeline.played_at(999), timeline.played_at(1000)), (999, 1500));
        // Two parts that follow each other are a single one.
        let same = [edit(1000, Some(10)), edit(1000, Some(1010))];
        let timeline = Timeline::new(&same, 1000, 1000, 0, false);
        assert_eq!(
            timeline.parts,
            [Part {
                start: 10,
                end: 2010,
                shift: -10
            }]
        );
        // There is nothing to play.
        let timeline = Timeline::new(&[edit(1000, None)], 1000, 1000, 7, false);
        assert_eq!(timeline.played_at(3), 10);
        assert!(!timeline.is_hidden(3, 1));
    }
}
