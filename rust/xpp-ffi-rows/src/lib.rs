//! What the C functions of XPP share: their status, and access to images that their callers own.
//!
//! This is a crate of its own because each static library is made of one object file per crate, and the linker takes whole
//! files.

use core::mem::{align_of, size_of};
use core::ops::Range;
use core::ptr;
use core::slice;
use std::panic::{catch_unwind, AssertUnwindSafe};

use xmf_color::Size;

/// `XppStatus` in C.
pub type XppStatus = i32;

/// `XppSuccess` in C.
pub const XPP_SUCCESS: XppStatus = 0;

/// `XppFailure` in C.
pub const XPP_FAILURE: XppStatus = -1;

/// Size of a BGRA pixel.
pub const BYTES_PER_PIXEL: usize = 4;

/// Runs the body of an exported function, which returns `None` when it refuses its arguments.
///
/// No panic is expected, but one must not go through C code.
#[inline]
pub fn status(body: impl FnOnce() -> Option<()>) -> XppStatus {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Some(())) => XPP_SUCCESS,
        Ok(None) | Err(_) => XPP_FAILURE,
    }
}

/// The rows of an image that the caller owns.
///
/// Slices are only made of one row at a time, and only of its pixels. So the rows of several planes can alternate in the
/// same memory, and other threads can use what is between them.
#[derive(Debug, Clone, Copy)]
pub struct Rows<T> {
    first: *mut T,
    step: isize,
    len: usize,
}

// SAFETY: This is only an address. The functions that use the memory are unsafe, and their callers prevent data races.
unsafe impl<T: Sync> Sync for Rows<T> {}

/// The memory from the first to the last byte of an image.
#[derive(Debug, Clone)]
pub struct Span {
    bytes: Range<usize>,
    has_separate_rows: bool,
}

impl Span {
    /// Tells whether no row of this image overlaps another one.
    #[must_use]
    #[inline]
    pub fn has_separate_rows(&self) -> bool {
        self.has_separate_rows
    }

    /// Tells whether two images have bytes in common, or alternate in the same memory.
    #[must_use]
    #[inline]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.bytes.start < other.bytes.end && other.bytes.start < self.bytes.end
    }
}

impl<T: Copy> Rows<T> {
    /// Describes `height` rows of `len` elements. Returns `None` when they cannot exist: the address of one of them is
    /// null or not aligned, or they do not fit in memory.
    ///
    /// `step` is in bytes. It does not matter for a single row.
    #[must_use]
    #[inline]
    pub fn new(first: *mut T, step: i32, len: usize, height: usize) -> Option<Self> {
        let step = isize::try_from(step).ok()?;
        let row_size = isize::try_from(len.checked_mul(size_of::<T>())?).ok()?;
        let last = isize::try_from(height.saturating_sub(1)).ok()?;
        last.checked_mul(step)?.checked_abs()?.checked_add(row_size)?;

        let is_aligned =
            first as usize % align_of::<T>() == 0 && (last == 0 || step.unsigned_abs() % align_of::<T>() == 0);
        (!first.is_null() && is_aligned).then_some(Self { first, step, len })
    }

    /// Same as [`Rows::new`], for rows to read.
    #[must_use]
    #[inline]
    pub fn new_const(first: *const T, step: i32, len: usize, height: usize) -> Option<Self> {
        Self::new(first.cast_mut(), step, len, height)
    }

    /// Returns the number of elements in a row.
    #[must_use]
    #[inline]
    pub fn row_len(self) -> usize {
        self.len
    }

    /// Returns the distance in bytes from a row to the next one.
    #[must_use]
    #[inline]
    pub fn step(self) -> isize {
        self.step
    }

    /// Returns the memory of the first `height` rows. It is not above the height given to [`Rows::new`].
    #[must_use]
    #[inline]
    pub fn span(self, height: usize) -> Span {
        let (first, last) = (self.first as usize, self.address(height.saturating_sub(1)) as usize);
        let row_size = self.len * size_of::<T>();
        Span {
            bytes: first.min(last)..first.max(last).saturating_add(row_size),
            has_separate_rows: height < 2 || self.step.unsigned_abs() >= row_size,
        }
    }

    /// Returns the same image without its first `y` rows. This is not above the height given to [`Rows::new`].
    #[must_use]
    #[inline]
    pub fn below(self, y: usize) -> Self {
        let first = self.address(y);
        Self { first, ..self }
    }

    /// Returns the address of row `y`, which is below the height given to [`Rows::new`].
    #[must_use]
    #[inline]
    pub fn address(self, y: usize) -> *mut T {
        // The distance to the last row was checked.
        let distance = self.step.unsigned_abs().wrapping_mul(y);
        let first = self.first.cast::<u8>();
        let row = if self.step < 0 {
            first.wrapping_sub(distance)
        } else {
            first.wrapping_add(distance)
        };
        row.cast()
    }

    /// Makes a slice of row `y`.
    ///
    /// # Safety
    ///
    /// Row `y` must be readable during `'a`, and nothing may write to it meanwhile.
    #[inline]
    pub unsafe fn row<'a>(self, y: usize) -> &'a [T] {
        // SAFETY: The address is aligned, the length was checked, and the caller guarantees the rest.
        unsafe { slice::from_raw_parts(self.address(y), self.len) }
    }

    /// Same as [`Rows::row`], for rows to write.
    ///
    /// # Safety
    ///
    /// Row `y` must be readable and writable during `'a`, and nothing else may use it meanwhile.
    #[inline]
    pub unsafe fn row_mut<'a>(self, y: usize) -> &'a mut [T] {
        // SAFETY: The address is aligned, the length was checked, and the caller guarantees the rest.
        unsafe { slice::from_raw_parts_mut(self.address(y), self.len) }
    }
}

impl<T: Copy + Default> Rows<T> {
    /// Calls `write` with row `y` of several planes.
    ///
    /// If these rows overlap, for example when the caller gives the same memory for the planes that it does not need, `write`
    /// gets other rows, which are then copied in order.
    ///
    /// # Safety
    ///
    /// The rows must be readable and writable, and nothing else may use them meanwhile.
    #[inline]
    pub unsafe fn write_rows<const N: usize, R>(
        planes: [Self; N],
        y: usize,
        write: impl FnOnce([&mut [T]; N]) -> R,
    ) -> R {
        let overlap = |a: Self, b: Self| {
            let (a_start, b_start) = (a.address(y) as usize, b.address(y) as usize);
            let (a_size, b_size) = (a.len * size_of::<T>(), b.len * size_of::<T>());
            a_start < b_start.saturating_add(b_size) && b_start < a_start.saturating_add(a_size)
        };
        let any_overlap = (0..N).any(|a| (0..a).any(|b| overlap(planes[a], planes[b])));
        if !any_overlap {
            // SAFETY: Same contract, and the rows have no byte in common.
            return write(planes.map(|plane| unsafe { plane.row_mut(y) }));
        }

        // SAFETY: Same contract.
        unsafe { Self::write_copies(planes, y, write) }
    }

    /// Does the same as [`Rows::write_rows`] for rows that overlap.
    ///
    /// # Safety
    ///
    /// Same as [`Rows::write_rows`].
    #[cold]
    unsafe fn write_copies<const N: usize, R>(
        planes: [Self; N],
        y: usize,
        write: impl FnOnce([&mut [T]; N]) -> R,
    ) -> R {
        let mut copies = planes.map(|plane| vec![T::default(); plane.len]);
        let mut slices = copies.iter_mut();
        let result = write(planes.map(|_| slices.next().map(Vec::as_mut_slice).unwrap_or_default()));
        for (plane, copy) in planes.iter().zip(&copies) {
            // SAFETY: The caller guarantees that the row is writable, and nothing else can use the copy.
            unsafe { ptr::copy_nonoverlapping(copy.as_ptr(), plane.address(y), copy.len()) };
        }
        result
    }
}

/// Returns the size of an image, or `None` if it does not fit in memory.
#[must_use]
#[inline]
pub fn image_size(width: u32, height: u32) -> Option<Size> {
    Some(Size {
        width: usize::try_from(width).ok()?,
        height: usize::try_from(height).ok()?,
    })
}

/// Tells whether an image has no pixel. Its addresses do not matter then.
#[must_use]
#[inline]
pub fn is_empty(size: Size) -> bool {
    size.width == 0 || size.height == 0
}

/// Reads a step that the headers declare as unsigned. The C code uses it as a signed one.
#[must_use]
#[inline]
pub fn signed(step: u32) -> i32 {
    i32::from_ne_bytes(step.to_ne_bytes())
}

/// Reads the addresses and steps of three planes. Returns `None` when they cannot exist, see [`Rows::new`].
///
/// # Safety
///
/// `planes` and `steps` must be null, or point to three readable values.
#[must_use]
#[allow(clippy::inline_always)] // Returning so many values through memory takes longer than reading them.
#[inline(always)]
pub unsafe fn read_planes<T: Copy, P: Address<T>>(
    planes: *const P,
    steps: *const u32,
    sizes: [Size; 3],
) -> Option<[Rows<T>; 3]> {
    if planes.is_null() || steps.is_null() {
        return None;
    }
    // One by one: if the caller has just written them, the processor cannot read several at once before the caches have them.
    let rows = |index: usize| {
        // SAFETY: It is not null, and the caller guarantees that there are three.
        let address = unsafe { planes.wrapping_add(index).read_unaligned() };
        // SAFETY: Same as above.
        let step = unsafe { steps.wrapping_add(index).read_unaligned() };
        let Size { width, height } = sizes[index];
        Rows::new(address.into_mut(), signed(step), width, height)
    };
    Some([rows(0)?, rows(1)?, rows(2)?])
}

/// The two kinds of pointers in the arrays of planes. [`Rows`] keeps the mutable one for both.
pub trait Address<T> {
    /// Returns the same address.
    fn into_mut(self) -> *mut T;
}

impl<T> Address<T> for *const T {
    fn into_mut(self) -> *mut T {
        self.cast_mut()
    }
}

impl<T> Address<T> for *mut T {
    fn into_mut(self) -> *mut T {
        self
    }
}

/// Returns the length of a row of BGRA, or `None` if it does not fit in memory.
#[must_use]
#[inline]
pub fn bgra_len(size: Size) -> Option<usize> {
    size.width.checked_mul(BYTES_PER_PIXEL)
}

/// Returns the size of one row of an image.
#[must_use]
#[inline]
pub fn one_row(size: Size) -> Size {
    Size { height: 1, ..size }
}

/// Returns the size of the U and V planes.
#[must_use]
#[inline]
pub fn half_rounded_up(size: Size) -> Size {
    Size {
        width: size.width.div_ceil(2),
        height: size.height.div_ceil(2),
    }
}
