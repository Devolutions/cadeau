//! Pitch lags of the subframes.

use super::tables::{CB_LAGS_STAGE2, CB_LAGS_STAGE2_10_MS, CB_LAGS_STAGE3, CB_LAGS_STAGE3_10_MS};
use super::MAX_SUBFRAMES;

pub(super) const MIN_LAG_MS: i32 = 2;
pub(super) const MAX_LAG_MS: i32 = 18;

/// The differences between the lag of a frame and the ones of its subframes, for each contour.
pub(super) fn contours(rate_khz: usize, subframes: usize, subframe: usize) -> &'static [i8] {
    match (rate_khz, subframes) {
        (8, MAX_SUBFRAMES) => &CB_LAGS_STAGE2[subframe],
        (8, _) => &CB_LAGS_STAGE2_10_MS[subframe],
        (_, MAX_SUBFRAMES) => &CB_LAGS_STAGE3[subframe],
        _ => &CB_LAGS_STAGE3_10_MS[subframe],
    }
}

/// Computes the lag of each subframe. The others are 0.
pub(super) fn decode_lags(lag_index: i16, contour: i8, rate_khz: usize, subframes: usize) -> [usize; MAX_SUBFRAMES] {
    let min = MIN_LAG_MS * rate_khz as i32;
    let max = MAX_LAG_MS * rate_khz as i32;
    let lag = min + i32::from(lag_index);
    let mut lags = [0; MAX_SUBFRAMES];
    for (k, out) in lags[..subframes].iter_mut().enumerate() {
        let delta = i32::from(contours(rate_khz, subframes, k)[contour as usize]);
        *out = (lag + delta).clamp(min, max) as usize;
    }
    lags
}
