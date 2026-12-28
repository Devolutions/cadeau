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
    const TILE: usize = 16;

    let changed = changed_bytes(first, second, pixel_row_len(size.width), size.height)?;
    Ok(changed.map(|bytes| {
        let left = bytes.left / (TILE * BYTES_PER_PIXEL) * TILE;
        let top = bytes.top / TILE * TILE;
        let right = (bytes.right / (TILE * BYTES_PER_PIXEL) + 1) * TILE;
        let bottom = (bytes.bottom / TILE + 1) * TILE;
        Rect {
            x: left,
            y: top,
            width: right.min(size.width) - left,
            height: bottom.min(size.height) - top,
        }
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
    const TILE: usize = 4;

    let changed = changed_bytes(first, second, size.width, size.height)?;
    Ok(changed.map(|bytes| {
        let (left, top) = (bytes.left / TILE, bytes.top / TILE);
        Rect {
            x: left * TILE,
            y: top * TILE,
            width: (bytes.right / TILE + 1 - left) * TILE,
            height: (bytes.bottom / TILE + 1 - top) * TILE,
        }
    }))
}

/// The first and last columns and rows that have a difference, in bytes.
struct Bounds {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

fn changed_bytes(
    first: Plane<'_, u8>,
    second: Plane<'_, u8>,
    row_len: usize,
    rows: usize,
) -> Result<Option<Bounds>, PlaneError> {
    first.check(PlaneName::Source, row_len, rows)?;
    second.check(PlaneName::Destination, row_len, rows)?;
    if row_len == 0 {
        return Ok(None);
    }

    let row_pair = |y| (first.row(y, row_len), second.row(y, row_len));
    let first_in = |y| {
        let (first, second) = row_pair(y);
        first_difference(first, second)
    };

    let Some((top, mut left)) = (0..rows).find_map(|y| Some((y, first_in(y)?))) else {
        return Ok(None);
    };
    // Row `top` has a difference, so there is always a result.
    let bottom = (top..rows).rev().find(|y| first_in(*y).is_some()).unwrap_or(top);
    let mut right = left;

    // What is from `left` to `right` cannot change the result, so it is skipped.
    for y in top..=bottom {
        let (first, second) = row_pair(y);
        if let Some(column) = first_difference(&first[..left], &second[..left]) {
            left = column;
        }
        if let Some(column) = last_difference(&first[right + 1..], &second[right + 1..]) {
            right += 1 + column;
        }
    }

    Ok(Some(Bounds {
        left,
        top,
        right,
        bottom,
    }))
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
