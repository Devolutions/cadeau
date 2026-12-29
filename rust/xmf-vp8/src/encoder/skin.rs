//! Detection of skin, on which artifacts are the most visible.

use crate::encoder::image::Image;

/// Blue and red chroma of the center of each skin tone, in 1/64.
const TONES: [(i32, i32); 5] = [(7463, 9614), (6400, 10240), (7040, 10240), (8320, 9280), (6800, 9614)];
/// Largest distance to each tone.
const MAX_DISTANCES: [i32; 5] = [1_400_000, 800_000, 800_000, 800_000, 800_000];

/// Updates which macroblocks look like skin.
///
/// `static_frames` is the number of frames since each macroblock last changed.
pub(crate) fn detect(map: &mut [bool], image: &Image<'_>, mb_cols: usize, static_frames: &[u8]) {
    let is_small = image.width() * image.height() <= 352 * 288;
    for (i, (is_skin, &static_frames)) in map.iter_mut().zip(static_frames).enumerate() {
        *is_skin = is_skin_mb(image, i / mb_cols, i % mb_cols, is_small, static_frames);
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

fn is_skin_mb(image: &Image<'_>, row: usize, col: usize, is_small: bool, static_frames: u8) -> bool {
    if static_frames > 60 {
        return false;
    }
    let is_moving = static_frames <= 25;
    let average = |p: usize, x: usize, y: usize| average(image, p, x, y);
    if !is_small {
        let (x, y) = (col * 16 + 7, row * 16 + 7);
        let chroma = (col * 8 + 3, row * 8 + 3);
        return is_skin(
            average(0, x, y),
            average(1, chroma.0, chroma.1),
            average(2, chroma.0, chroma.1),
            is_moving,
        );
    }
    let count = [(0, 0), (0, 1), (1, 0), (1, 1)]
        .into_iter()
        .filter(|&(block_row, block_col)| {
            let (row, col) = (row * 2 + block_row, col * 2 + block_col);
            is_skin(
                average(0, col * 8 + 3, row * 8 + 3),
                average(1, col * 4 + 1, row * 4 + 1),
                average(2, col * 4 + 1, row * 4 + 1),
                is_moving,
            )
        })
        .count();
    count >= 2
}

/// Average of 2x2 samples of a plane. The last samples of the image are repeated outside of it.
fn average(image: &Image<'_>, p: usize, x: usize, y: usize) -> i32 {
    let sum: i32 = [y, y + 1]
        .into_iter()
        .map(|y| {
            let row = image.row(p, y);
            let sample = |x: usize| i32::from(row[x.min(row.len() - 1)]);
            sample(x) + sample(x + 1)
        })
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
