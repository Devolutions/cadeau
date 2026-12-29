use core::ops::Range;
use std::sync::Mutex;

use xmf_xpp::rows::{compare32_tiles, compare8_rows, Tiles};
use xmf_xpp::{Rect, Size};
use xpp_ffi_rows::{image_size, is_empty, status, Rows, XppStatus, BYTES_PER_PIXEL, XPP_FAILURE};

use crate::large::{for_all_rows, Limits};
use crate::simd;
use crate::tiles::{changed_rows, changed_tiles};
use crate::vectors::Instructions;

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

impl XppRect {
    /// Returns a value with the same bytes in memory.
    ///
    /// It is made with shifts, because the compiler goes through the memory for a cast.
    #[inline]
    fn to_bits(self) -> u64 {
        let mut fields = [self.left, self.top, self.right, self.bottom];
        if cfg!(target_endian = "little") {
            // The first field has the lowest bits.
            fields.reverse();
        }
        let bits = |field: i16| u64::from(u16::from_ne_bytes(field.to_ne_bytes()));
        fields.into_iter().fold(0, |value, field| value << 16 | bits(field))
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
        if Limits::THREADS.are_above(size) {
            // SAFETY: The caller guarantees that the rows are readable.
            return Some(unsafe { compare_rows::<0>(images, size, 0..size.height) });
        }
        // SAFETY: Same as above.
        unsafe { compare_large(images, size) }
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
        if size.width == TILE8 {
            // SAFETY: The caller guarantees that the rows are readable.
            return Some(unsafe { compare_narrow_rows::<TILE8>(images, size, usize::MAX) });
        }
        Some(compare8_rows(size, move |y| {
            // SAFETY: The caller guarantees that the rows are readable.
            images.map(|image| unsafe { image.row(y) })
        }))
    };
    // SAFETY: Same contract.
    unsafe { answer(rect, changed) }
}

/// Compares some rows of both images.
///
/// `AHEAD` is how many bytes after each part the processor is asked to load, or 0.
///
/// # Safety
///
/// These rows must be readable.
#[inline]
unsafe fn compare_rows<const AHEAD: usize>(images: [Rows<u8>; 2], size: Size, rows: Range<usize>) -> Option<Rect> {
    if size.width > TILE {
        // SAFETY: Same contract.
        return unsafe { compare_wide_rows::<AHEAD>(images, size, rows) };
    }
    let images = images.map(|image| image.below(rows.start));
    let part = Size {
        height: rows.len(),
        ..size
    };
    // SAFETY: Same contract.
    let rect = unsafe { compare_narrow_rows::<TILE>(images, part, rows.len()) }?;
    Some(below(rect, rows.start))
}

/// Compares two images that are not wider than a tile, which has `HEIGHT` rows. The result ends at `limit` at most.
///
/// # Safety
///
/// The rows must be readable, with at least 4 bytes.
#[inline(always)]
#[allow(clippy::inline_always)] // In a call, the result goes through the memory, which takes longer than comparing a few rows.
unsafe fn compare_narrow_rows<const HEIGHT: usize>(images: [Rows<u8>; 2], size: Size, limit: usize) -> Option<Rect> {
    // SAFETY: Same contract.
    let (first, last) = unsafe { changed_rows::<HEIGHT>(images, size.height) }?;
    let top = first / HEIGHT * HEIGHT;
    Some(Rect {
        x: 0,
        y: top,
        width: size.width,
        height: ((last / HEIGHT + 1) * HEIGHT).min(limit) - top,
    })
}

/// Does the same as [`compare_rows`], for rows of more than [`TILE`] pixels.
///
/// It is not inlined, so that the function for C has less to save for small images.
///
/// # Safety
///
/// Same as [`compare_rows`].
#[inline(never)]
unsafe fn compare_wide_rows<const AHEAD: usize>(images: [Rows<u8>; 2], size: Size, rows: Range<usize>) -> Option<Rect> {
    let part = Size {
        height: rows.len(),
        ..size
    };
    let columns = images[0].row_len().div_ceil(TILE * BYTES_PER_PIXEL);
    let instructions = Instructions::detect();
    let changed = compare32_tiles(part, |tiles| {
        assert!(tiles.columns.end <= columns && tiles.rows.end <= part.height);
        let tiles = Tiles {
            rows: rows.start + tiles.rows.start..rows.start + tiles.rows.end,
            ..tiles
        };
        // SAFETY: The tiles are inside of these rows, which have more than 16 pixels.
        unsafe { changed_tiles::<AHEAD>(images, tiles, instructions) }
    });
    changed.map(|rect| below(rect, rows.start))
}

/// Width and height of a tile in pixels, for [`Xpp_Compare32`] and for [`Xpp_Compare8`].
const TILE: usize = 16;
const TILE8: usize = 4;

fn below(rect: Rect, distance: usize) -> Rect {
    Rect {
        y: rect.y + distance,
        ..rect
    }
}

/// Does the same as [`compare_rows`] for the whole image, on several threads. Returns `None` if one of them fails.
///
/// # Safety
///
/// The images must be readable.
#[allow(clippy::option_option)] // `None` is an error, as in all the functions here.
#[inline(never)]
unsafe fn compare_large(images: [Rows<u8>; 2], size: Size) -> Option<Option<Rect>> {
    /// In bytes. Between 128 and 512, there is little difference.
    const AHEAD: usize = 256;

    // Parts that start with a row of tiles have the same tiles as the whole image.
    // SAFETY: Same contract.
    let compare = |rows: Range<usize>| unsafe { compare_rows::<AHEAD>(images, size, rows) };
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
    for_all_rows(
        middle_size,
        Limits::THREADS_FOR_ANY_SIZE,
        || true,
        |part, _| {
            let rect = compare(middle.start + part.start..middle.start + part.end);
            let mut changed = changed.lock().ok()?;
            *changed = union(*changed, rect);
            Some(())
        },
    )?;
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
    // A single write, because a caller that reads all the fields at once would wait for several ones.
    let fields = area.map(XppRect::from).unwrap_or_default().to_bits();
    // SAFETY: It is not null, and the caller guarantees that it is writable. The size is the same.
    unsafe { rect.cast::<u64>().write_unaligned(fields) };
    if area.is_some() {
        1
    } else {
        status
    }
}
