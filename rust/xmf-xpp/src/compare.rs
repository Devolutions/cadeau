use core::ops::Range;

use bytemuck::cast;
use wide::u8x16;

use crate::error::{PlaneError, PlaneName};
use crate::plane::{pixel_row_len, Plane, BYTES_PER_PIXEL};
use crate::{Rect, Size};

/// Compares two images of 4-byte pixels, and returns the area that contains all differences.
///
/// The area is made of whole 16x16 tiles, cut at the edges of the image. Returns `None` when the
/// images are equal. The alpha bytes are compared too.
///
/// # Errors
///
/// Fails when a plane cannot hold an image of this size.
pub fn compare32(first: Plane<'_, u8>, second: Plane<'_, u8>, size: Size) -> Result<Option<Rect>, PlaneError> {
    let row_len = pixel_row_len(size.width);
    first.check(PlaneName::Source, row_len, size.height)?;
    second.check(PlaneName::Destination, row_len, size.height)?;
    Ok(compare32_rows(size, |y| {
        [first, second].map(|plane| plane.row(y, row_len))
    }))
}

/// Compares two images of 1-byte pixels, and returns the area that contains all differences.
///
/// The area is made of whole 4x4 tiles, so it can end up to 3 pixels outside the image. Returns
/// `None` when the images are equal.
///
/// # Errors
///
/// Fails when a plane cannot hold an image of this size.
pub fn compare8(first: Plane<'_, u8>, second: Plane<'_, u8>, size: Size) -> Result<Option<Rect>, PlaneError> {
    first.check(PlaneName::Source, size.width, size.height)?;
    second.check(PlaneName::Destination, size.width, size.height)?;
    Ok(compare8_rows(size, |y| {
        [first, second].map(|plane| plane.row(y, size.width))
    }))
}

/// Does the same as [`compare32`](crate::compare32), with a function that returns a row of each image.
///
/// It can be called several times for the same row. What is missing from one of the two rows counts as equal.
#[inline]
pub fn compare32_rows<'a>(size: Size, rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy) -> Option<Rect> {
    compare32_tiles(size, rows, |row_len| {
        changed_wide_rows::<TILE32>(rows, row_len, size.height)
    })
}

/// Does the same as [`compare32_rows`], and calls `before_part` with each part of two long rows before it reads them.
///
/// This cannot change the result, but it can ask the processor to load what comes after. A part has 256 bytes.
#[inline]
pub fn compare32_rows_with_hint<'a>(
    size: Size,
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    before_part: impl Fn([&[u8]; 2]) + Copy,
) -> Option<Rect> {
    compare32_tiles(size, rows, |row_len| {
        changed_wide_rows_with_hint::<TILE32>(rows, before_part, row_len, size.height)
    })
}

/// Width and height of the tiles of [`compare32`].
const TILE32: usize = 16;

/// `find_wide_rows` is a version of [`changed_wide_rows`], which gets the length of a row.
#[inline]
fn compare32_tiles<'a>(
    size: Size,
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    find_wide_rows: impl Fn(usize) -> Option<(usize, usize)>,
) -> Option<Rect> {
    let row_len = pixel_row_len(size.width);
    let area = changed_area::<{ TILE32 * BYTES_PER_PIXEL }, TILE32>(rows, find_wide_rows, row_len, size.height)?;
    let (left, right) = (area.left / BYTES_PER_PIXEL, area.right / BYTES_PER_PIXEL);
    Some(Rect {
        x: left,
        y: area.top,
        width: right.min(size.width) - left,
        height: area.bottom.min(size.height) - area.top,
    })
}

/// Does the same as [`compare8`](crate::compare8), with a function that returns a row of each image.
///
/// It can be called several times for the same row. What is missing from one of the two rows counts as equal.
#[inline]
pub fn compare8_rows<'a>(size: Size, rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy) -> Option<Rect> {
    const TILE: usize = 4;

    let find_wide_rows = |row_len| changed_wide_rows::<TILE>(rows, row_len, size.height);
    let area = changed_area::<TILE, TILE>(rows, find_wide_rows, size.width, size.height)?;
    Some(Rect {
        x: area.left,
        y: area.top,
        width: area.right - area.left,
        height: area.bottom - area.top,
    })
}

/// The tiles that contain all the differences. The columns are in bytes.
struct Area {
    left: usize,
    top: usize,
    /// After the last tile, so it can be past the end of the rows.
    right: usize,
    /// Same as `right`.
    bottom: usize,
}

/// `WIDTH` is the one of a tile in bytes, and `HEIGHT` is in rows. See [`compare32_tiles`] for `find_wide_rows`.
#[inline]
fn changed_area<'a, const WIDTH: usize, const HEIGHT: usize>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    find_wide_rows: impl Fn(usize) -> Option<(usize, usize)>,
    row_len: usize,
    height: usize,
) -> Option<Area> {
    // The rows of an empty image can be anywhere, so they must not be read.
    let (first_row, last_row) = if row_len == 0 {
        None
    } else if row_len < VECTOR {
        changed_rows::<HEIGHT>(rows, row_len, height, short_rows_differ)
    } else if row_len <= BLOCK {
        changed_narrow_rows::<HEIGHT>(rows, row_len, height)
    } else {
        find_wide_rows(row_len)
    }?;
    let (top, bottom) = (first_row / HEIGHT * HEIGHT, (last_row / HEIGHT + 1) * HEIGHT);
    let (left, right) = if row_len <= WIDTH {
        (0, WIDTH)
    } else {
        changed_columns::<WIDTH>(rows, row_len, first_row..bottom.min(height))?
    };
    Some(Area {
        left,
        top,
        right,
        bottom,
    })
}

const VECTOR: usize = 16;
/// Bytes compared at once.
const BLOCK: usize = 64;

/// Returns the start of a row of each image, with the same length.
#[inline]
fn row_pair<'a>(rows: impl Fn(usize) -> [&'a [u8]; 2], row_len: usize, y: usize) -> (&'a [u8], &'a [u8]) {
    let [first, second] = rows(y);
    let len = row_len.min(first.len()).min(second.len());
    (&first[..len], &second[..len])
}

/// Returns the first row that has a difference, and a row in the last tiles that have one.
#[inline]
fn changed_rows<'a, const HEIGHT: usize>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    row_len: usize,
    height: usize,
    differ: impl Fn(&[u8], &[u8]) -> bool,
) -> Option<(usize, usize)> {
    let is_changed = |y: &usize| {
        let (first, second) = row_pair(rows, row_len, *y);
        differ(first, second)
    };
    let first_row = (0..height).find(is_changed)?;
    // The other rows of these tiles cannot change the result.
    let below = first_row / HEIGHT * HEIGHT + HEIGHT;
    let last_row = (below..height).rev().find(is_changed);
    Some((first_row, last_row.unwrap_or(first_row)))
}

/// Does the same as [`changed_rows`], for rows of [`VECTOR`] to [`BLOCK`] bytes.
#[inline(never)]
fn changed_narrow_rows<'a, const HEIGHT: usize>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    row_len: usize,
    height: usize,
) -> Option<(usize, usize)> {
    changed_rows::<HEIGHT>(rows, row_len, height, narrow_rows_differ)
}

/// Does the same as [`changed_rows`], for rows of more than [`BLOCK`] bytes.
#[inline(never)]
fn changed_wide_rows<'a, const HEIGHT: usize>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    row_len: usize,
    height: usize,
) -> Option<(usize, usize)> {
    changed_rows::<HEIGHT>(rows, row_len, height, differ)
}

/// Does the same as [`changed_wide_rows`], and calls `before_part` with each part of the rows before it reads it.
///
/// It is apart because the other one is slower for small images when they share more code.
#[inline(never)]
fn changed_wide_rows_with_hint<'a, const HEIGHT: usize>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    before_part: impl Fn([&[u8]; 2]) + Copy,
    row_len: usize,
    height: usize,
) -> Option<(usize, usize)> {
    const PART: usize = 256;

    changed_rows::<HEIGHT>(rows, row_len, height, |first, second| {
        let mut parts = first.chunks_exact(PART).zip(second.chunks_exact(PART));
        let have_difference = |(first, second): (&[u8], &[u8])| {
            before_part([first, second]);
            different_bits(first, second) != u8x16::ZERO
        };
        let rest = first.len() / PART * PART;
        parts.any(have_difference) || (rest < first.len() && differ(&first[rest..], &second[rest..]))
    })
}

/// Returns the left edge of the first tiles that have a difference, and the right edge of the last ones, in bytes.
#[inline(never)]
fn changed_columns<'a, const WIDTH: usize>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    row_len: usize,
    mut range: Range<usize>,
) -> Option<(usize, usize)> {
    let (first, second) = row_pair(rows, row_len, range.start);
    let column = first_difference(first, second)?;
    let mut left = column / WIDTH * WIDTH;
    let mut right = left + WIDTH;
    // What is from `left` to `right` cannot change the result, so it is skipped.
    while !range.is_empty() && (left > 0 || right < row_len) {
        let (first, second) = row_pair(rows, row_len, range.start);
        let end = left.min(first.len());
        if left > 0 && differ(&first[..end], &second[..end]) {
            left = first_difference(&first[..end], &second[..end])? / WIDTH * WIDTH;
        }
        let start = right.min(first.len());
        if right < row_len && differ(&first[start..], &second[start..]) {
            let column = start + last_difference(&first[start..], &second[start..])?;
            right = (column / WIDTH + 1) * WIDTH;
        }
        range.start += 1;
    }
    Some((left, right))
}

/// Tells whether two rows of the same length differ.
#[inline]
fn differ(first: &[u8], second: &[u8]) -> bool {
    const LARGE: usize = 4 * BLOCK;

    let len = first.len();
    if len <= BLOCK {
        return narrow_rows_differ(first, second);
    }
    let have_difference = |start: usize, size: usize| {
        different_bits(&first[start..start + size], &second[start..start + size]) != u8x16::ZERO
    };
    let rest = len % LARGE;
    if (0..len - rest)
        .step_by(LARGE)
        .any(|start| have_difference(start, LARGE))
    {
        return true;
    }
    // The last block can start before the others end.
    rest != 0
        && ((len - rest..len - BLOCK)
            .step_by(BLOCK)
            .any(|start| have_difference(start, BLOCK))
            || have_difference(len - BLOCK, BLOCK))
}

/// Does the same as [`differ`], for at most [`BLOCK`] bytes.
#[inline]
fn narrow_rows_differ(first: &[u8], second: &[u8]) -> bool {
    let Some(last) = first.len().checked_sub(VECTOR) else {
        return short_rows_differ(first, second);
    };
    // The vectors overlap unless there are exactly 64 bytes.
    let bits = [0, VECTOR, 2 * VECTOR, last]
        .into_iter()
        .fold(u8x16::ZERO, |bits, start| {
            let start = start.min(last);
            bits | different_bits(&first[start..start + VECTOR], &second[start..start + VECTOR])
        });
    bits != u8x16::ZERO
}

/// Does the same as [`differ`], for less than [`VECTOR`] bytes.
#[inline]
fn short_rows_differ(first: &[u8], second: &[u8]) -> bool {
    let (mut first, mut second) = (first, second);
    while let ([a0, a1, a2, a3, a_rest @ ..], [b0, b1, b2, b3, b_rest @ ..]) = (first, second) {
        if u32::from_ne_bytes([*a0, *a1, *a2, *a3]) != u32::from_ne_bytes([*b0, *b1, *b2, *b3]) {
            return true;
        }
        (first, second) = (a_rest, b_rest);
    }
    first.iter().zip(second).any(|(first, second)| first != second)
}

/// Returns bits that are all 0 if two slices are equal. Their length is a multiple of [`VECTOR`].
#[inline]
fn different_bits(first: &[u8], second: &[u8]) -> u8x16 {
    let vectors = first.chunks_exact(VECTOR).zip(second.chunks_exact(VECTOR));
    vectors.fold(u8x16::ZERO, |bits, (first, second)| bits | (load(first) ^ load(second)))
}

/// Returns the index of the first byte that differs. Both slices have the same length.
#[inline]
fn first_difference(first: &[u8], second: &[u8]) -> Option<usize> {
    let (mut first, mut second) = (first, second);
    let mut start = 0;
    while first.len() >= BLOCK {
        if different_bits(&first[..BLOCK], &second[..BLOCK]) != u8x16::ZERO {
            return Some(start + low_zeros(differences::<BLOCK>(first, second)));
        }
        (first, second) = (&first[BLOCK..], &second[BLOCK..]);
        start += BLOCK;
    }
    while first.len() >= VECTOR {
        let differences = differences::<VECTOR>(first, second);
        if differences != 0 {
            return Some(start + low_zeros(differences));
        }
        (first, second) = (&first[VECTOR..], &second[VECTOR..]);
        start += VECTOR;
    }
    let differences = short_differences(first, second);
    (differences != 0).then(|| start + low_zeros(differences))
}

/// Returns the index of the last byte that differs. Both slices have the same length.
///
/// It reads backwards, so that a difference near the end is found at once.
#[inline]
fn last_difference(first: &[u8], second: &[u8]) -> Option<usize> {
    let mut end = first.len();
    while end >= BLOCK {
        let start = end - BLOCK;
        let (first, second) = (&first[start..end], &second[start..end]);
        if different_bits(first, second) != u8x16::ZERO {
            return Some(start + high_bit(differences::<BLOCK>(first, second)));
        }
        end = start;
    }
    while end >= VECTOR {
        let start = end - VECTOR;
        let differences = differences::<VECTOR>(&first[start..end], &second[start..end]);
        if differences != 0 {
            return Some(start + high_bit(differences));
        }
        end = start;
    }
    let differences = short_differences(&first[..end], &second[..end]);
    (differences != 0).then(|| high_bit(differences))
}

/// The index of the lowest bit that is set. There must be one.
#[inline]
fn low_zeros(bits: u64) -> usize {
    usize::try_from(bits.trailing_zeros()).unwrap_or_default()
}

/// The index of the highest bit that is set. There must be one.
#[inline]
fn high_bit(bits: u64) -> usize {
    usize::try_from(bits.ilog2()).unwrap_or_default()
}

/// Returns one bit for each of the first `N` bytes, up to 64, which is 1 if they differ.
#[inline]
fn differences<const N: usize>(first: &[u8], second: &[u8]) -> u64 {
    let vectors = first[..N].chunks_exact(VECTOR).zip(second[..N].chunks_exact(VECTOR));
    vectors.enumerate().fold(0, |bits, (index, (first, second))| {
        let equal = load(first).cmp_eq(load(second)).move_mask();
        bits | u64::from(!equal.unsigned_abs() & 0xFFFF) << (index * VECTOR)
    })
}

/// The same for fewer than [`VECTOR`] bytes.
#[inline]
fn short_differences(first: &[u8], second: &[u8]) -> u64 {
    let mut bits = 0;
    let mut start = 0;
    let (mut first, mut second) = (first.chunks_exact(4), second.chunks_exact(4));
    for (first, second) in first.by_ref().zip(second.by_ref()) {
        for (index, (first, second)) in first.iter().zip(second).enumerate() {
            bits |= u64::from(first != second) << (start + index);
        }
        start += 4;
    }
    for (index, (first, second)) in first.remainder().iter().zip(second.remainder()).enumerate() {
        bits |= u64::from(first != second) << (start + index);
    }
    bits
}

#[inline]
fn load(bytes: &[u8]) -> u8x16 {
    let mut vector = [0; VECTOR];
    vector.copy_from_slice(bytes);
    cast(vector)
}
