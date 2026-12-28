//! What the encoder does at each speed, and automatic selection of the speed.

use crate::common::loop_filter::FilterKind;
use crate::common::modes::MbMode;
use crate::encoder::mode_decision::{ModeSlot, MODES, MODE_COUNT};

/// Slowest speed of the real-time mode. The slower ones of libvpx are not reachable.
pub(crate) const MIN_SPEED: u8 = 4;
pub(crate) const MAX_SPEED: u8 = 16;

/// How precise the motion vectors are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubPixelSearch {
    /// Several rounds of half then quarter pixels.
    Iterative,
    Quarter,
    Half,
    None,
}

/// Number of macroblocks by variance of their best prediction, in steps of 128.
pub(crate) type ErrorHistogram = [u32; 1024];

/// What the encoder does in a frame.
#[derive(Debug, Clone)]
pub(crate) struct SpeedFeatures {
    pub(crate) speed: u8,
    /// Whether to use diamond searches instead of hexagons.
    pub(crate) has_diamond_search: bool,
    pub(crate) sub_pixel: SubPixelSearch,
    /// Whether to start motion searches from vectors of the neighbors.
    pub(crate) predicts_mvs: bool,
    /// Whether to try the filter levels on whole frames.
    pub(crate) has_full_filter_search: bool,
    pub(crate) filter_kind: FilterKind,
    /// Error under which each mode is not tried, before scaling. `None` never tries the mode.
    pub(crate) thresholds: [Option<i32>; MODE_COUNT],
    /// Tries a mode at most once out of this number of macroblocks, when it is not zero.
    pub(crate) periods: [u32; MODE_COUNT],
}

impl SpeedFeatures {
    /// `ref_frames` is the number of reference frames, and `errors` is about the last frame.
    pub(crate) fn new(
        speed: u8,
        ref_frames: usize,
        static_threshold: u32,
        macroblocks: usize,
        errors: &ErrorHistogram,
    ) -> Self {
        let new_mv_threshold =
            (speed > 6).then(|| new_mv_threshold(speed, static_threshold, macroblocks as u32, errors));
        Self {
            speed,
            has_diamond_search: speed == 4,
            sub_pixel: match speed {
                0..=4 => SubPixelSearch::Iterative,
                5..=8 => SubPixelSearch::Quarter,
                9..=14 => SubPixelSearch::Half,
                _ => SubPixelSearch::None,
            },
            predicts_mvs: speed <= 6,
            has_full_filter_search: speed == 4,
            filter_kind: if speed >= 14 {
                FilterKind::Simple
            } else {
                FilterKind::Normal
            },
            thresholds: MODES.map(|slot| {
                let threshold = threshold(speed, slot)?;
                Some(match new_mv_threshold {
                    Some(base) if slot.ref_slot > 0 && slot.ref_slot <= ref_frames => {
                        match (slot.mode, slot.ref_slot) {
                            (MbMode::NewMv, 1) => base,
                            (MbMode::NewMv, _) => base << 1,
                            (MbMode::NearestMv | MbMode::NearMv, 1) => base >> 1,
                            (MbMode::NearestMv | MbMode::NearMv, _) => base,
                            _ => threshold,
                        }
                    }
                    _ => threshold,
                })
            }),
            periods: MODES.map(|slot| period(speed, slot)),
        }
    }
}

fn threshold(speed: u8, ModeSlot { mode, ref_slot }: ModeSlot) -> Option<i32> {
    match (mode, ref_slot) {
        (MbMode::Dc, _) | (MbMode::ZeroMv | MbMode::NearestMv | MbMode::NearMv, 1) => Some(0),
        (MbMode::ZeroMv | MbMode::NearestMv | MbMode::NearMv, _) | (MbMode::NewMv, 1) => Some(2000),
        (MbMode::NewMv, _) => Some(if speed == 4 { 2500 } else { 4000 }),
        (MbMode::Vertical | MbMode::Horizontal | MbMode::TrueMotion, _) => (speed <= 6).then_some(2000),
        (MbMode::Blocks, _) => (speed <= 5).then_some(5000),
        (MbMode::SplitMv, _) => None,
    }
}

fn period(speed: u8, ModeSlot { mode, ref_slot }: ModeSlot) -> u32 {
    let by_speed = |slow, periods: [u32; 3]| match speed {
        0..=9 => slow,
        10 => periods[0],
        11 => periods[1],
        _ => periods[2],
    };
    match (mode, ref_slot) {
        (MbMode::Dc | MbMode::TrueMotion | MbMode::SplitMv, _)
        | (MbMode::ZeroMv | MbMode::NearestMv | MbMode::NearMv, 1) => 0,
        (MbMode::ZeroMv | MbMode::NearestMv, _) => by_speed(0, [2, 4, 8]),
        (MbMode::NearMv, _) => by_speed(2, [4, 8, 16]),
        (MbMode::Vertical | MbMode::Horizontal | MbMode::Blocks, _) => {
            if speed == 4 {
                2
            } else {
                4
            }
        }
        (MbMode::NewMv, 1) => by_speed(0, [0, 4, 8]),
        (MbMode::NewMv, _) => by_speed(4, [8, 16, 32]),
    }
}

/// Error under which a motion search is not useful: that of the best macroblocks of the last frame.
fn new_mv_threshold(speed: u8, static_threshold: u32, macroblocks: u32, errors: &ErrorHistogram) -> i32 {
    let first = (static_threshold.max(2000) >> 7).min(errors.len() as u32) as usize;
    let good: u32 = errors[..first].iter().sum();
    let min_count = u32::from(speed - 6).wrapping_mul(macroblocks.wrapping_sub(good));
    let mut sum = 0;
    let bin = errors[first..]
        .iter()
        .position(|&count| {
            sum += count;
            10 * sum >= min_count
        })
        .map_or(errors.len(), |position| first + position);
    ((bin as i32 - 1) << 7).max(2000)
}

/// Selection of the speed from the time that the frames take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct AutomaticSpeed {
    speed: u8,
    /// Average time for a frame, in microseconds. Zero when it was not measured since the last change.
    frame_time: u32,
    /// Average of half of the time for a frame, computed separately.
    half_time: u32,
}

/// Ratio of the available time to the time for a frame above which the speed decreases, in percents, by speed.
const SLOW_DOWN_RATIOS: [i32; MAX_SPEED as usize + 1] = [
    1000, 200, 150, 130, 150, 125, 120, 115, 115, 115, 115, 115, 115, 115, 115, 115, 105,
];

impl AutomaticSpeed {
    pub(crate) fn new(share: u8) -> Self {
        Self {
            // libvpx starts with the setting itself as the speed.
            speed: share,
            ..Self::default()
        }
    }

    /// Chooses the speed of the next frame. `share` is the time to leave to other programs, in sixteenths.
    pub(crate) fn select(&mut self, share: u8, framerate: f64) -> u8 {
        let available = ((1_000_000.0 / framerate) as i32).wrapping_mul(16 - i32::from(share)) / 16;
        let (frame, half) = (self.frame_time as i32, self.half_time as i32);
        if half >= available || frame.wrapping_sub(half) >= available {
            self.change_to(self.speed + 4);
        } else if half == 0 {
            self.speed = MIN_SPEED;
        } else {
            if available.wrapping_mul(100) < frame.wrapping_mul(95) {
                self.change_to(self.speed + 2);
            }
            let ratio = SLOW_DOWN_RATIOS[usize::from(self.speed)];
            if available.wrapping_mul(100) > (self.frame_time as i32).wrapping_mul(ratio) {
                self.change_to((self.speed - 1).max(MIN_SPEED));
            }
        }
        self.speed
    }

    fn change_to(&mut self, speed: u8) {
        *self = Self {
            speed: speed.min(MAX_SPEED),
            ..Self::default()
        };
    }

    /// Updates the averages with the time spent on a frame, in microseconds.
    pub(crate) fn add_frame(&mut self, time: u32) {
        let average = |average: u32, time: u32| {
            if average == 0 {
                time
            } else {
                average.wrapping_mul(7).wrapping_add(time) >> 3
            }
        };
        self.frame_time = average(self.frame_time, time);
        if time / 2 > 0 {
            self.half_time = average(self.half_time, time / 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speeds at 25 frames per second, for frames that all take the same time, in milliseconds.
    fn speeds(share: u8, frames: usize, milliseconds: u32) -> Vec<u8> {
        let mut speed = AutomaticSpeed::new(share);
        (0..frames)
            .map(|_| {
                let selected = speed.select(share, 25.0);
                speed.add_frame(milliseconds * 1000);
                selected
            })
            .collect()
    }

    #[test]
    fn fast_frames_have_the_slowest_speed() {
        assert_eq!(speeds(0, 5, 0), [4; 5]);
        assert_eq!(speeds(0, 5, 10), [4; 5]);
        assert_eq!(speeds(12, 5, 2), [4; 5]);
    }

    #[test]
    fn speed_increases_when_frames_take_too_long() {
        // The time for a frame is 40 ms. Far above it, each frame is 4 speeds faster.
        assert_eq!(speeds(0, 5, 100), [4, 8, 12, 16, 16]);
        // A little above it, the speed increases by 2, then decreases by 1 because the averages restart.
        assert_eq!(speeds(0, 4, 50), [4, 5, 6, 7]);
    }

    #[test]
    fn speed_decreases_when_frames_are_fast() {
        let mut speed = AutomaticSpeed::new(8);
        let mut select = |milliseconds: u32| {
            speed.add_frame(milliseconds * 1000);
            speed.select(0, 25.0)
        };
        // At speed 8, a frame must take less than 40 / 1.15 ms.
        assert_eq!(select(36), 8);
        assert_eq!([(); 5].map(|()| select(10)), [7, 6, 5, 4, 4]);
    }

    #[test]
    fn share_leaves_time_to_other_programs() {
        assert_eq!(speeds(0, 3, 15), [4, 4, 4]);
        assert_eq!(speeds(12, 3, 15), [4, 5, 6]);
        // Nothing is left for the encoder.
        assert_eq!(speeds(16, 4, 1), [16, 16, 16, 16]);
    }

    #[test]
    fn average_follows_the_last_frames() {
        let mut speed = AutomaticSpeed::new(0);
        speed.add_frame(800);
        assert_eq!((speed.frame_time, speed.half_time), (800, 400));
        speed.add_frame(1600);
        assert_eq!((speed.frame_time, speed.half_time), (900, 450));
        speed.add_frame(1);
        assert_eq!((speed.frame_time, speed.half_time), (787, 450));
    }
}
