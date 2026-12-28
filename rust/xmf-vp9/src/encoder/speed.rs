//! What each preset searches (`vp9_speed_features.c`).

use super::bitstream::{CoefSearch, CoefUpdates};
use super::block::BILINEAR;
use crate::codec::tables::{DC_PRED, SWITCHABLE, TM_PRED};

pub const BLOCK_4X4: u8 = 0;
pub const BLOCK_32X32: u8 = 9;

/// Trade-off between speed and quality.
///
/// libvpx numbers its speeds from 0 to 9. A higher speed gives a lower quality. Only the speeds that XMF uses exist here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Speed {
    /// The best quality.
    Four,
    /// Much faster than four.
    Six,
    /// The fastest.
    Nine,
}

impl Speed {
    pub fn number(self) -> u32 {
        match self {
            Speed::Four => 4,
            Speed::Six => 6,
            Speed::Nine => 9,
        }
    }
}

/// The most precise vectors of a search.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Precision {
    Quarter,
    Half,
}

impl Precision {
    /// How many times a search halves its distance after it found the best whole sample.
    pub fn rounds(self) -> u32 {
        match self {
            Precision::Quarter => 2,
            Precision::Half => 1,
        }
    }
}

/// What the settings of a frame depend on.
#[derive(Clone, Copy, Debug)]
pub struct Conditions {
    pub is_key: bool,
    pub width: usize,
    pub height: usize,
    /// Number of frames before this one, with those that were dropped.
    pub video_frame: u32,
    pub average_inter_qindex: i32,
    /// From 0 to 100.
    pub average_low_motion: i32,
    pub follows_dropped_frame: bool,
}

/// The settings of a frame.
#[derive(Clone, Debug)]
pub struct SpeedFeatures {
    pub speed: Speed,
    /// Whether the mode of a block comes from estimates rather than from its true cost.
    pub is_estimating: bool,
    /// How the partition of an inter frame is found, for the fastest preset.
    pub uses_network_partition: bool,
    pub adaptive_threshold: i32,
    pub breakout_distortion: i64,
    pub breakout_rate: i32,
    /// Whether blocks may be predicted from the source, when few of them are intra blocks.
    pub skips_encoding: bool,
    pub precision: Precision,
    pub detects_overshoot: bool,
    /// Whether vectors that are not zero only get half samples, and the others quarters.
    pub adapts_precision: bool,
    /// Whether a superblock can have the same blocks as in the last frame.
    pub copies_partition: bool,
    /// Whether the small blocks of key frames also get their modes from estimates.
    pub estimates_small_key_blocks: bool,
    /// Whether the first estimate of a small block is good enough.
    pub trusts_model: bool,
    pub largest_intra_size: u8,
    /// The last one of the intra modes to try in inter frames.
    pub last_intra_mode: u8,
    /// Whether only every other block looks for its filter.
    pub alternates_filters: bool,
    pub no_16x16_partition: bool,
    pub default_filter: u8,
    pub partition_threshold_factor: i64,
    pub coef_search: CoefSearch,
}

impl SpeedFeatures {
    pub fn new(speed: Speed, conditions: &Conditions) -> Self {
        let Conditions {
            is_key, width, height, ..
        } = *conditions;
        let area = width * height;
        let is_large = width.min(height) >= 720;
        let is_estimating = speed >= Speed::Six;
        let is_fastest = speed == Speed::Nine;
        let uses_network_partition = is_fastest && !is_key && area <= 352 * 288;
        let is_noisy_and_small =
            !is_key && area <= 320 * 240 && conditions.average_inter_qindex > 208 && conditions.video_frame > 8;
        SpeedFeatures {
            speed,
            is_estimating,
            uses_network_partition,
            adaptive_threshold: if is_fastest { 4 } else { 2 },
            breakout_distortion: match (is_estimating, is_large) {
                (false, _) => 1 << 19,
                (true, true) => 1 << 25,
                (true, false) => 1 << 23,
            },
            breakout_rate: if is_estimating { 200 } else { 80 },
            skips_encoding: speed != Speed::Six,
            precision: if is_fastest {
                Precision::Half
            } else {
                Precision::Quarter
            },
            detects_overshoot: is_estimating && !is_key,
            adapts_precision: is_fastest,
            copies_partition: is_fastest && !conditions.follows_dropped_frame,
            estimates_small_key_blocks: is_fastest,
            trusts_model: is_fastest && !is_key,
            largest_intra_size: BLOCK_32X32,
            last_intra_mode: if is_fastest { DC_PRED } else { TM_PRED },
            alternates_filters: is_fastest || (is_estimating && area > 1280 * 720),
            no_16x16_partition: (is_fastest && !is_key && width >= 320 && height >= 240) || is_noisy_and_small,
            default_filter: if is_fastest && conditions.average_low_motion < 70 {
                BILINEAR
            } else {
                SWITCHABLE
            },
            partition_threshold_factor: if is_fastest && area >= 640 * 360 { 2 } else { 1 },
            coef_search: CoefSearch {
                updates: if is_key {
                    CoefUpdates::TwoPasses
                } else {
                    CoefUpdates::OnePass
                },
                step: if is_estimating { 4 } else { 1 },
                small_transforms: !is_key,
            },
        }
    }
}
