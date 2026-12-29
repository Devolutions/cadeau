use core::ops::Range;
use std::sync::Mutex;

use xmf_xpp::rows::{compare32_rows, compare32_rows_with_hint, compare8_rows};
use xmf_xpp::{Rect, Size};
use xpp_ffi_rows::{image_size, is_empty, status, Rows, XppStatus, BYTES_PER_PIXEL, XPP_FAILURE};

use crate::large::{for_all_rows, Limits};
use crate::simd;
use crate::uncached::load_ahead;

/// `XppRect` in C. The right and bottom edges are outside of the rectangle.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XppRect {
    /// Left edge.
    pub left: i16,
    /// Top edge.
    pub top: i16,
    /// Right edge.
    pub right: i16,
    /// Bottom edge.
    pub bottom: i16,
}

impl From<Rect> for XppRect {
    fn from(rect: Rect) -> Self {
        Self {
            left: low_word(rect.x),
            top: low_word(rect.y),
            right: low_word(rect.x + rect.width),
            bottom: low_word(rect.y + rect.height),
        }
    }
}

/// Keeps the lowest 16 bits, as the C code does for images that are too large for an [`XppRect`].
fn low_word(value: usize) -> i16 {
    let [low, high, ..] = value.to_le_bytes();
    i16::from_le_bytes([low, high])
}

/// Compares two images of 4-byte pixels.
///
/// Returns 1 if they are different, with the tiles of 16x16 pixels that contain the differences, cut at the edges of the
/// image. Returns 0 with an empty rectangle if they are equal, and `XPP_FAILURE` if the arguments are refused.
///
/// # Safety
///
/// `data1` and `data2` must be null or point to readable images of this size. `rect` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn Xpp_Compare32(
    data1: *const u8,
    step1: i32,
    data2: *const u8,
    step2: i32,
    width: i32,
    height: i32,
    rect: *mut XppRect,
) -> XppStatus {
    let changed = || {
        let Some((size, images)) = images([(data1, step1), (data2, step2)], width, height, BYTES_PER_PIXEL)? else {
            return Some(None);
        };
        // SAFETY: The caller guarantees that the rows are readable.
        let row_pair = move |y| images.map(|image| unsafe { image.row(y) });
        if Limits::THREADS.are_above(size) {
            return Some(compare32_rows(size, row_pair));
        }
        compare_large(size, row_pair)
    };
    // SAFETY: Same contract.
    unsafe { answer(rect, changed) }
}

/// Compares two images of 1-byte pixels.
///
/// Does the same as [`Xpp_Compare32`], but with tiles of 4x4 pixels, which are not cut at the edges of the image.
///
/// # Safety
///
/// `data1` and `data2` must be null or point to readable images of this size. `rect` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn Xpp_Compare8(
    data1: *const u8,
    step1: i32,
    data2: *const u8,
    step2: i32,
    width: i32,
    height: i32,
    rect: *mut XppRect,
) -> XppStatus {
    let changed = || {
        let Some((size, images)) = images([(data1, step1), (data2, step2)], width, height, 1)? else {
            return Some(None);
        };
        Some(compare8_rows(size, move |y| {
            // SAFETY: The caller guarantees that the rows are readable.
            images.map(|image| unsafe { image.row(y) })
        }))
    };
    // SAFETY: Same contract.
    unsafe { answer(rect, changed) }
}

/// Does the same as [`compare32_rows`] on several threads. Returns `None` if one of them fails.
#[allow(clippy::option_option)] // `None` is an error, as in all the functions here.
#[inline(never)]
fn compare_large<'a>(size: Size, row_pair: impl Fn(usize) -> [&'a [u8]; 2] + Copy + Sync) -> Option<Option<Rect>> {
    /// Parts that start with a row of tiles have the same tiles as the whole image.
    const TILE: usize = 16;
    /// In bytes. Between 4096 and 16384, there is little difference.
    const DISTANCE: usize = 8192;

    let compare = |rows: Range<usize>| {
        let height = rows.len();
        let size = Size { height, ..size };
        let load_ahead = |parts: [&[u8]; 2]| parts.into_iter().for_each(|part| load_ahead(part, DISTANCE));
        let changed = compare32_rows_with_hint(size, move |y| row_pair(rows.start + y), load_ahead);
        changed.map(|rect| Rect {
            y: rows.start + rect.y,
            ..rect
        })
    };
    // Finding out that the whole image changed takes less time than starting a thread.
    let edge = size.height.div_ceil(32).next_multiple_of(TILE).min(size.height);
    let middle = edge..edge.max((size.height - edge) / TILE * TILE);
    let edges = union(compare(0..edge), compare(middle.end..size.height));
    let whole = Rect {
        x: 0,
        y: 0,
        width: size.width,
        height: size.height,
    };
    if edges == Some(whole) || middle.is_empty() {
        return Some(edges);
    }

    let changed = Mutex::new(edges);
    let middle_size = Size {
        height: middle.len(),
        ..size
    };
    for_all_rows(middle_size, Limits::THREADS_FOR_ANY_SIZE, &[], &[], |part, _| {
        let rect = compare(middle.start + part.start..middle.start + part.end);
        let mut changed = changed.lock().ok()?;
        *changed = union(*changed, rect);
        Some(())
    })?;
    changed.into_inner().ok()
}

/// Returns the smallest rectangle that contains both.
fn union(first: Option<Rect>, second: Option<Rect>) -> Option<Rect> {
    let (Some(a), Some(b)) = (first, second) else {
        return first.or(second);
    };
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Some(Rect {
        x,
        y,
        width: (a.x + a.width).max(b.x + b.width) - x,
        height: (a.y + a.height).max(b.y + b.height) - y,
    })
}

/// Describes both images. Returns `Some(None)` if they are empty, thus equal.
fn images(
    images: [(*const u8, i32); 2],
    width: i32,
    height: i32,
    bytes_per_pixel: usize,
) -> Option<Option<(Size, [Rows<u8>; 2])>> {
    let size = image_size(width.max(0).unsigned_abs(), height.max(0).unsigned_abs())?;
    if is_empty(size) {
        return Some(None);
    }
    let row_len = size.width.checked_mul(bytes_per_pixel)?;
    let [first, second] = images.map(|(data, step)| Rows::new_const(data, step, row_len, size.height));
    Some(Some((size, [first?, second?])))
}

/// Writes the rectangle, and returns the status. `changed` returns `None` when it refuses its arguments.
///
/// # Safety
///
/// `rect` must be null or writable.
unsafe fn answer(rect: *mut XppRect, changed: impl FnOnce() -> Option<Option<Rect>>) -> XppStatus {
    simd::init();
    if rect.is_null() {
        return XPP_FAILURE;
    }
    let mut area = None;
    let status = status(|| {
        area = changed()?;
        Some(())
    });
    // SAFETY: It is not null, and the caller guarantees that it is writable.
    unsafe { rect.write(area.map(XppRect::from).unwrap_or_default()) };
    if area.is_some() {
        1
    } else {
        status
    }
}
