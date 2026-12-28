//! Detection of skin, on which artifacts are the most visible.

use crate::common::frame::{FrameBuffer, PlaneBuffer};

/// Blue and red chroma of the center of each skin tone, in 1/64.
const TONES: [(i32, i32); 5] = [(7463, 9614), (6400, 10240), (7040, 10240), (8320, 9280), (6800, 9614)];
/// Largest distance to each tone.
const MAX_DISTANCES: [i32; 5] = [1_400_000, 800_000, 800_000, 800_000, 800_000];

/// Updates which macroblocks look like skin.
///
/// `static_frames` is the number of frames since each macroblock last changed.
pub(crate) fn detect(
    map: &mut [bool],
    frame: &FrameBuffer,
    (width, height): (u32, u32),
    mb_cols: usize,
    static_frames: &[u8],
) {
    let is_small = width * height <= 352 * 288;
    for (i, (is_skin, &static_frames)) in map.iter_mut().zip(static_frames).enumerate() {
        *is_skin = is_skin_mb(frame, i / mb_cols, i % mb_cols, is_small, static_frames);
    }

    // Remove isolated macroblocks, and fill holes. The changes affect the next macroblocks.
    let mb_rows = map.len() / mb_cols;
    for row in 1..mb_rows.saturating_sub(1) {
        for col in 1..mb_cols.saturating_sub(1) {
            let index = row * mb_cols + col;
            let count = [index - mb_cols, index, index + mb_cols]
                .into_iter()
                .flat_map(|center| &map[center - 1..=center + 1])
                .filter(|&&is_skin| is_skin)
                .count();
            if map[index] && count < 2 {
                map[index] = false;
            } else if !map[index] && count == 8 {
                map[index] = true;
            }
        }
    }
}

fn is_skin_mb(frame: &FrameBuffer, row: usize, col: usize, is_small: bool, static_frames: u8) -> bool {
    if static_frames > 60 {
        return false;
    }
    let is_moving = static_frames <= 25;
    let [y, u, v] = &frame.planes;
    if !is_small {
        let (x, y_row) = (col * 16 + 7, row * 16 + 7);
        let chroma = (col * 8 + 3, row * 8 + 3);
        return is_skin(
            average(y, x, y_row),
            average(u, chroma.0, chroma.1),
            average(v, chroma.0, chroma.1),
            is_moving,
        );
    }
    let count = [(0, 0), (0, 1), (1, 0), (1, 1)]
        .into_iter()
        .filter(|&(block_row, block_col)| {
            let (row, col) = (row * 2 + block_row, col * 2 + block_col);
            is_skin(
                average(y, col * 8 + 3, row * 8 + 3),
                average(u, col * 4 + 1, row * 4 + 1),
                average(v, col * 4 + 1, row * 4 + 1),
                is_moving,
            )
        })
        .count();
    count >= 2
}

/// Average of 2x2 samples.
fn average(plane: &PlaneBuffer, x: usize, y: usize) -> i32 {
    let position = plane.at(x, y);
    let sum: i32 = [
        position,
        position + 1,
        position + plane.stride,
        position + plane.stride + 1,
    ]
    .into_iter()
    .map(|position| i32::from(plane.data[position]))
    .sum();
    (sum + 2) >> 2
}

fn is_skin(y: i32, cb: i32, cr: i32, is_moving: bool) -> bool {
    if !(40..=220).contains(&y) || (cb == 128 && cr == 128) || (cb > 150 && cr < 110) {
        return false;
    }
    for (tone, max_distance) in TONES.into_iter().zip(MAX_DISTANCES) {
        let distance = distance(cb, cr, tone);
        if distance < max_distance {
            let is_too_dark = y < 60 && distance > 3 * (max_distance >> 2);
            let is_too_far = !is_moving && distance > max_distance >> 1;
            return !is_too_dark && !is_too_far;
        }
        if distance > max_distance << 3 {
            return false;
        }
    }
    false
}

/// Distance between a color and a tone, with the covariance of the tones.
fn distance(cb: i32, cr: i32, (tone_cb, tone_cr): (i32, i32)) -> i32 {
    let (cb, cr) = ((cb << 6) - tone_cb, (cr << 6) - tone_cr);
    let round = |value: i32| (value + (1 << 9)) >> 10;
    4107 * round(cb * cb) + 2 * 1663 * round(cb * cr) + 2157 * round(cr * cr)
}
