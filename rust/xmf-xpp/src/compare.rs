use crate::error::{PlaneError, PlaneName};
use crate::plane::{pixel_row_len, Plane, BYTES_PER_PIXEL};
use crate::{Rect, Size};

/// Bytes compared at once.
const CHUNK: usize = 256;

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
pub fn compare32_rows<'a>(size: Size, rows: impl Fn(usize) -> [&'a [u8]; 2]) -> Option<Rect> {
    const TILE: usize = 16;

    let bytes = changed_bytes(rows, pixel_row_len(size.width), size.height)?;
    let left = bytes.left / (TILE * BYTES_PER_PIXEL) * TILE;
    let top = bytes.top / TILE * TILE;
    let right = (bytes.right / (TILE * BYTES_PER_PIXEL) + 1) * TILE;
    let bottom = (bytes.bottom / TILE + 1) * TILE;
    Some(Rect {
        x: left,
        y: top,
        width: right.min(size.width) - left,
        height: bottom.min(size.height) - top,
    })
}

/// Does the same as [`compare8`](crate::compare8), with a function that returns a row of each image.
///
/// It can be called several times for the same row. What is missing from one of the two rows counts as equal.
pub fn compare8_rows<'a>(size: Size, rows: impl Fn(usize) -> [&'a [u8]; 2]) -> Option<Rect> {
    const TILE: usize = 4;

    let bytes = changed_bytes(rows, size.width, size.height)?;
    let (left, top) = (bytes.left / TILE, bytes.top / TILE);
    Some(Rect {
        x: left * TILE,
        y: top * TILE,
        width: (bytes.right / TILE + 1 - left) * TILE,
        height: (bytes.bottom / TILE + 1 - top) * TILE,
    })
}

/// The first and last columns and rows that have a difference, in bytes.
struct Bounds {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

fn changed_bytes<'a>(rows: impl Fn(usize) -> [&'a [u8]; 2], row_len: usize, height: usize) -> Option<Bounds> {
    if row_len == 0 {
        // The rows can be anywhere, so they must not be read.
        return None;
    }

    let row_pair = |y| {
        let [first, second] = rows(y);
        let len = row_len.min(first.len()).min(second.len());
        (&first[..len], &second[..len])
    };
    let first_in = |y| {
        let (first, second) = row_pair(y);
        first_difference(first, second)
    };

    let (top, mut left) = (0..height).find_map(|y| Some((y, first_in(y)?)))?;
    // Row `top` has a difference, so there is always a result.
    let bottom = (top..height).rev().find(|y| first_in(*y).is_some()).unwrap_or(top);
    let mut right = left;

    // What is from `left` to `right` cannot change the result, so it is skipped.
    for y in top..=bottom {
        let (first, second) = row_pair(y);
        if let Some(column) = first_difference(start(first, left), start(second, left)) {
            left = column;
        }
        if let Some(column) = last_difference(end(first, right + 1), end(second, right + 1)) {
            right += 1 + column;
        }
    }

    Some(Bounds {
        left,
        top,
        right,
        bottom,
    })
}

/// The bytes before a column. The row can be shorter.
fn start(row: &[u8], column: usize) -> &[u8] {
    &row[..column.min(row.len())]
}

/// The bytes from a column. The row can be shorter.
fn end(row: &[u8], column: usize) -> &[u8] {
    row.get(column..).unwrap_or_default()
}

fn first_difference(first: &[u8], second: &[u8]) -> Option<usize> {
    let mut chunks = first.chunks(CHUNK).zip(second.chunks(CHUNK));
    let chunk = chunks.position(|(first, second)| differs(first, second))?;
    let start = chunk * CHUNK;
    let pairs = first[start..].iter().zip(&second[start..]);
    Some(start + pairs.take(CHUNK).position(|(first, second)| first != second)?)
}

/// Reads each byte once whatever the differences are, then only a part of the last block that differs.
fn last_difference(first: &[u8], second: &[u8]) -> Option<usize> {
    let mut last = None;
    for (index, (first, second)) in first.chunks(CHUNK).zip(second.chunks(CHUNK)).enumerate() {
        if differs(first, second) {
            last = Some((index * CHUNK, first, second));
        }
    }
    let (start, first, second) = last?;
    let mut pairs = first.iter().zip(second);
    Some(start + pairs.rposition(|(first, second)| first != second)?)
}

fn differs(first: &[u8], second: &[u8]) -> bool {
    // With a constant length and no early exit, the compiler uses vectors.
    if let (Ok(first), Ok(second)) = (<&[u8; CHUNK]>::try_from(first), <&[u8; CHUNK]>::try_from(second)) {
        first
            .iter()
            .zip(second)
            .fold(0, |bits, (first, second)| bits | (first ^ second))
            != 0
    } else {
        first != second
    }
}
