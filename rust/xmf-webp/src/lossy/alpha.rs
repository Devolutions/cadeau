//! Compression of the transparency, without loss.
//!
//! The data is the same as the one of libwebp.

use crate::alpha::Filter;
use crate::error::OutOfMemory;
use crate::{lossless, memory};

/// Compresses the transparency of a picture.
pub(super) fn encode(values: &[u8], width: usize) -> Result<Vec<u8>, OutOfMemory> {
    // Most filters make pictures with few values larger.
    const MAX_UNFILTERED_VALUES: usize = 16;

    let mut is_used = [false; 256];
    for &value in values {
        is_used[usize::from(value)] = true;
    }
    let best = encode_filtered(values, width, Filter::None)?;
    if is_used.iter().filter(|&&is_used| is_used).count() <= MAX_UNFILTERED_VALUES {
        return Ok(best);
    }
    match choose_filter(values, width) {
        Filter::None => Ok(best),
        filter => {
            let filtered = encode_filtered(&apply(filter, values, width)?, width, filter)?;
            Ok(if filtered.len() < best.len() { filtered } else { best })
        }
    }
}

/// Compresses values that are already filtered.
fn encode_filtered(values: &[u8], width: usize, filter: Filter) -> Result<Vec<u8>, OutOfMemory> {
    let compressed = lossless::encode_alpha(values, width)?;
    let (method, data) = if compressed.len() > values.len() {
        (0, values)
    } else {
        (1, &compressed[..])
    };
    let mut chunk = memory::with_room(1 + data.len())?;
    chunk.push(method | (filter as u8) << 2);
    chunk.extend_from_slice(data);
    Ok(chunk)
}

fn predict_gradient(left: u8, above: u8, above_left: u8) -> u8 {
    (i32::from(left) + i32::from(above) - i32::from(above_left)).clamp(0, 255) as u8
}

/// Returns the differences between the values and their predictions.
fn apply(filter: Filter, values: &[u8], width: usize) -> Result<Vec<u8>, OutOfMemory> {
    let mut residuals = memory::with_room(values.len())?;
    let (first, _) = values.split_at(width);
    residuals.push(first[0]);
    residuals.extend(first.windows(2).map(|pair| pair[1].wrapping_sub(pair[0])));
    for (above, row) in values.chunks_exact(width).zip(values.chunks_exact(width).skip(1)) {
        let pairs = above.windows(2).zip(row.windows(2));
        residuals.push(row[0].wrapping_sub(above[0]));
        match filter {
            Filter::None | Filter::Horizontal => {
                residuals.extend(pairs.map(|(_, row)| row[1].wrapping_sub(row[0])));
            }
            Filter::Vertical => residuals.extend(pairs.map(|(above, row)| row[1].wrapping_sub(above[1]))),
            Filter::Gradient => residuals
                .extend(pairs.map(|(above, row)| row[1].wrapping_sub(predict_gradient(row[0], above[1], above[0])))),
        }
    }
    Ok(residuals)
}

/// Returns the filter whose residuals have the fewest different sizes, from a fourth of the values.
fn choose_filter(values: &[u8], width: usize) -> Filter {
    const FILTERS: [Filter; 4] = [Filter::None, Filter::Horizontal, Filter::Vertical, Filter::Gradient];

    let height = values.len() / width;
    // A bit for each size of the residuals.
    let mut sizes = [0u32; 4];
    for y in (2..height.saturating_sub(1)).step_by(2) {
        let above = &values[(y - 1) * width..][..width];
        let row = &values[y * width..][..width];
        let mut mean = i32::from(row[0]);
        for x in (2..width.saturating_sub(1)).step_by(2) {
            let value = row[x];
            let predictions = [
                mean as u8,
                row[x - 1],
                above[x],
                predict_gradient(row[x - 1], above[x], above[x - 1]),
            ];
            for (sizes, prediction) in sizes.iter_mut().zip(predictions) {
                *sizes |= 1 << (value.abs_diff(prediction) >> 4);
            }
            mean = (3 * mean + i32::from(value) + 2) >> 2;
        }
    }
    let score = |sizes: u32| -> u32 { (0..16).filter(|size| sizes >> size & 1 == 1).sum() };
    let scores = sizes.map(score);
    // The first one of the best filters.
    let best = (0..FILTERS.len()).min_by_key(|&i| scores[i]).unwrap_or_default();
    FILTERS[best]
}
