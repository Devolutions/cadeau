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
    let row_len = pixel_row_len(size.width);
    if row_len <= BLOCK {
        let area = changed_area::<BLOCK, TILE32>(rows, row_len, size.height)?;
        return Some(area.in_pixels(size));
    }
    compare32_tiles(size, move |tiles| changed_tiles_of(rows, row_len, tiles))
}

/// Does the same as [`compare32`](crate::compare32), with a function that compares tiles of both images.
///
/// It returns the first and last column of these tiles that have a difference. It is never called twice for the same tile. The
/// tiles of a row of tiles follow each other, rather than the rows of pixels. For images that are not in the caches, this is
/// faster: the processor loads each row in advance, and 16 rows at the same time.
#[inline]
pub fn compare32_tiles(size: Size, find: impl Fn(Tiles) -> Option<(usize, usize)> + Copy) -> Option<Rect> {
    let row_len = pixel_row_len(size.width);
    Some(changed_tiles(find, row_len, size.height)?.in_pixels(size))
}

/// Some tiles next to each other, to compare. Each one has rows of 64 bytes, or less at the end of the rows of the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tiles {
    /// The columns of tiles. There is at least one.
    pub columns: Range<usize>,
    /// The rows of pixels. There are 16, or less at the end of the image.
    pub rows: Range<usize>,
}

/// Width and height of the tiles of [`compare32`]. A row of a tile has [`BLOCK`] bytes.
const TILE32: usize = 16;

/// Does the same as [`compare8`](crate::compare8), with a function that returns a row of each image.
///
/// It can be called several times for the same row. What is missing from one of the two rows counts as equal.
#[inline]
pub fn compare8_rows<'a>(size: Size, rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy) -> Option<Rect> {
    const TILE: usize = 4;

    let area = changed_area::<TILE, TILE>(rows, size.width, size.height)?;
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

impl Area {
    /// Cuts the area at the edges of an image of 4-byte pixels.
    #[inline]
    fn in_pixels(self, size: Size) -> Rect {
        let (left, right) = (self.left / BYTES_PER_PIXEL, self.right / BYTES_PER_PIXEL);
        Rect {
            x: left,
            y: self.top,
            width: right.min(size.width) - left,
            height: self.bottom.min(size.height) - self.top,
        }
    }
}

/// Compares whole rows. `WIDTH` is the one of a tile in bytes, and `HEIGHT` is in rows.
#[inline]
fn changed_area<'a, const WIDTH: usize, const HEIGHT: usize>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    row_len: usize,
    height: usize,
) -> Option<Area> {
    if row_len <= VECTOR {
        // With a loop for each kind of length, the processor has less to do for each row.
        return if row_len >= 8 {
            changed_short_area::<WIDTH, HEIGHT>(rows, row_len, height, |bytes| {
                load_ends64(bytes).unwrap_or_else(|| load_short(bytes))
            })
        } else {
            changed_short_area::<WIDTH, HEIGHT>(rows, row_len, height, |bytes| {
                load_ends32(bytes).unwrap_or_else(|| load_short(bytes))
            })
        };
    }
    let (first_row, last_row) = if row_len <= BLOCK {
        changed_narrow_rows::<HEIGHT>(rows, row_len, height)
    } else {
        changed_wide_rows::<HEIGHT>(rows, row_len, height)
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

/// Does the same as [`changed_area`], for rows of at most [`VECTOR`] bytes.
#[inline]
fn changed_short_area<'a, const WIDTH: usize, const HEIGHT: usize>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    row_len: usize,
    height: usize,
    load: impl Fn(&[u8]) -> u128,
) -> Option<Area> {
    // The rows of an empty image can be anywhere, so they must not be read.
    if row_len == 0 {
        return None;
    }
    let find = |tile: usize| {
        let start = tile * HEIGHT;
        let differences = (start..height.min(start + HEIGHT)).fold(0, |bits, y| {
            let (first, second) = row_pair(rows, row_len, y);
            bits | (load(first) ^ load(second))
        });
        (differences != 0).then_some((tile, differences))
    };
    let tiles = height.div_ceil(HEIGHT);
    let (top, mut differences) = (0..tiles).find_map(find)?;
    let mut bottom = top;
    if let Some((tile, others)) = (top + 1..tiles).rev().find_map(find) {
        bottom = tile;
        differences |= others;
    }
    let (left, right) = if row_len <= WIDTH {
        (0, WIDTH)
    } else {
        differences = (top + 1..bottom)
            .filter_map(find)
            .fold(differences, |bits, (_, others)| bits | others);
        (
            first_byte(differences) / WIDTH * WIDTH,
            (last_byte(differences) / WIDTH + 1) * WIDTH,
        )
    };
    Some(Area {
        left,
        top: top * HEIGHT,
        right,
        bottom: (bottom + 1) * HEIGHT,
    })
}

/// Compares tiles of [`TILE32`] rows of [`BLOCK`] bytes. See [`compare32_tiles`].
#[inline]
fn changed_tiles(find: impl Fn(Tiles) -> Option<(usize, usize)> + Copy, row_len: usize, height: usize) -> Option<Area> {
    let columns = row_len.div_ceil(BLOCK);
    let tile_rows = height.div_ceil(TILE32);
    let find = |row: usize, columns: Range<usize>| {
        let start = row * TILE32;
        let rows = start..height.min(start + TILE32);
        find(Tiles { columns, rows })
    };

    let (top, (mut left, mut right)) = (0..tile_rows).find_map(|row| Some((row, find(row, 0..columns)?)))?;
    let mut below = (top + 1..tile_rows).rev();
    let mut bottom = top;
    if let Some((row, (first, last))) = below.find_map(|row| Some((row, find(row, 0..columns)?))) {
        bottom = row;
        left = left.min(first);
        right = right.max(last);
    }
    // Between these rows, only what is outside of the columns can change the result.
    for row in top + 1..bottom {
        if left > 0 {
            left = find(row, 0..left).map_or(left, |(first, _)| first);
        }
        if right + 1 < columns {
            right = find(row, right + 1..columns).map_or(right, |(_, last)| last);
        }
    }
    Some(Area {
        left: left * BLOCK,
        top: top * TILE32,
        right: (right + 1) * BLOCK,
        bottom: (bottom + 1) * TILE32,
    })
}

/// Finds the first and last tiles that have a difference, in images whose rows have more than [`BLOCK`] bytes.
#[inline(never)]
fn changed_tiles_of<'a>(
    rows: impl Fn(usize) -> [&'a [u8]; 2] + Copy,
    row_len: usize,
    Tiles { columns, rows: range }: Tiles,
) -> Option<(usize, usize)> {
    let bits_of_row = |start: usize, y: usize| {
        let block = |row: &'a [u8]| <&[u8; BLOCK]>::try_from(row.get(start..start + BLOCK)?).ok();
        let [first, second] = rows(y).map(block);
        // This is faster than a branch for the rows that are too short.
        let (first, second) = first.zip(second).unwrap_or((&[0; BLOCK], &[0; BLOCK]));
        different_bits(first, second)
    };
    let rows_differ = |start: usize, range: Range<usize>| {
        let bits = range.fold(u8x16::ZERO, |bits, y| bits | bits_of_row(start, y));
        bits != u8x16::ZERO
    };
    let differs = |column: &usize| {
        let tile_start = column * BLOCK;
        // The last block starts before its tile, so that it ends with the rows.
        let start = tile_start.min(row_len - BLOCK);
        // With a constant number of rows, there is no loop.
        let differs = if range.len() == TILE32 {
            rows_differ(start, range.start..range.start + 4)
                || rows_differ(start, range.start + 4..range.start + TILE32)
        } else {
            rows_differ(start, range.clone())
        };
        let is_exact = start == tile_start;
        differs
            && (is_exact
                || range
                    .clone()
                    .any(|y| last_part_differs(row_pair(rows, row_len, y), tile_start)))
    };
    let first = columns.clone().find(differs)?;
    let last = (first + 1..columns.end).rev().find(differs);
    Some((first, last.unwrap_or(first)))
}

/// Compares the last bytes of two rows, less than a [`BLOCK`].
#[inline(never)]
fn last_part_differs((first, second): (&[u8], &[u8]), start: usize) -> bool {
    let start = start.min(first.len());
    narrow_rows_differ(&first[start..], &second[start..])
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

/// Does the same as [`differ`], for at most [`VECTOR`] bytes.
#[inline]
fn short_rows_differ(first: &[u8], second: &[u8]) -> bool {
    short_differences(first, second) != 0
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
    (differences != 0).then(|| start + first_byte(differences))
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
    (differences != 0).then(|| last_byte(differences))
}

/// The index of the lowest byte that is not 0. There must be one.
#[inline]
fn first_byte(bits: u128) -> usize {
    usize::try_from(bits.trailing_zeros() / 8).unwrap_or_default()
}

/// The index of the highest byte that is not 0. There must be one.
#[inline]
fn last_byte(bits: u128) -> usize {
    usize::try_from(bits.ilog2() / 8).unwrap_or_default()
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

/// Returns the bits that differ in two slices of the same length, at most [`VECTOR`] bytes. The first byte has the lowest bits.
#[inline]
fn short_differences(first: &[u8], second: &[u8]) -> u128 {
    load_short(first) ^ load_short(second)
}

/// Loads at most [`VECTOR`] bytes, and adds zeros after them.
#[inline]
fn load_short(bytes: &[u8]) -> u128 {
    let value = load_ends64(bytes).or_else(|| load_ends32(bytes));
    value.unwrap_or_else(|| {
        bytes
            .iter()
            .rev()
            .fold(0, |value: u32, byte| value << 8 | u32::from(*byte))
            .into()
    })
}

/// Does the same for 8 to 16 bytes, with two parts that can have some in common.
#[inline]
fn load_ends64(bytes: &[u8]) -> Option<u128> {
    let (start, end) = both_ends(bytes)?;
    Some(u128::from(u64::from_le_bytes(start)) | u128::from(u64::from_le_bytes(end)) << (8 * (bytes.len() - 8)))
}

/// Does the same for 4 to 8 bytes.
#[inline]
fn load_ends32(bytes: &[u8]) -> Option<u128> {
    let (start, end) = both_ends(bytes)?;
    let value = u64::from(u32::from_le_bytes(start)) | u64::from(u32::from_le_bytes(end)) << (8 * (bytes.len() - 4));
    Some(value.into())
}

/// Returns the first and the last `N` bytes, if there are as many.
#[inline]
fn both_ends<const N: usize>(bytes: &[u8]) -> Option<([u8; N], [u8; N])> {
    let start = bytes.get(..N)?.try_into().ok()?;
    let end = bytes[bytes.len() - N..].try_into().ok()?;
    Some((start, end))
}

#[inline]
fn load(bytes: &[u8]) -> u8x16 {
    let mut vector = [0; VECTOR];
    vector.copy_from_slice(bytes);
    cast(vector)
}
