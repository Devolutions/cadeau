use crate::error::{PlaneError, PlaneName};

/// Size of a BGRA pixel in bytes.
pub(crate) const BYTES_PER_PIXEL: usize = 4;

/// Rows to read, with the distance between the starts of two rows.
///
/// To use a part of an image, set `start` to `y * stride` plus the offset of the first column. If
/// the rows go up in memory, `start` is at the last row of the buffer and `stride` is negative.
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a, T> {
    /// The buffer that holds the rows.
    pub data: &'a [T],
    /// Index of the first element of the top row.
    pub start: usize,
    /// Distance from a row to the next one, in elements.
    pub stride: isize,
}

/// Rows to write, with the distance between the starts of two rows.
///
/// Works like [`Plane`]. What is between the rows is never written.
#[derive(Debug)]
pub struct PlaneMut<'a, T> {
    /// The buffer that holds the rows.
    pub data: &'a mut [T],
    /// Index of the first element of the top row.
    pub start: usize,
    /// Distance from a row to the next one, in elements.
    pub stride: isize,
}

impl<'a, T> Plane<'a, T> {
    /// Uses a whole buffer whose first row is at the start.
    #[must_use]
    pub fn new(data: &'a [T], stride: isize) -> Self {
        Self { data, start: 0, stride }
    }

    pub(crate) fn check(&self, name: PlaneName, row_len: usize, rows: usize) -> Result<(), PlaneError> {
        check(name, self.data.len(), self.start, self.stride, row_len, rows)
    }

    /// Returns a row. The plane must have been checked for this row and this length.
    pub(crate) fn row(&self, y: usize, len: usize) -> &'a [T] {
        &self.data[row_offset(self.start, self.stride, y)..][..len]
    }
}

impl<'a, T> PlaneMut<'a, T> {
    /// Uses a whole buffer whose first row is at the start.
    #[must_use]
    pub fn new(data: &'a mut [T], stride: isize) -> Self {
        Self { data, start: 0, stride }
    }

    pub(crate) fn check(&self, name: PlaneName, row_len: usize, rows: usize) -> Result<(), PlaneError> {
        check(name, self.data.len(), self.start, self.stride, row_len, rows)
    }

    /// Returns a row. The plane must have been checked for this row and this length.
    pub(crate) fn row_mut(&mut self, y: usize, len: usize) -> &mut [T] {
        &mut self.data[row_offset(self.start, self.stride, y)..][..len]
    }
}

/// Returns the length in bytes of a row of pixels. A row that is too long does not fit in any buffer.
#[inline]
pub(crate) fn pixel_row_len(width: usize) -> usize {
    width.saturating_mul(BYTES_PER_PIXEL)
}

/// Returns the first elements of a row that was given apart from its plane.
#[inline]
pub(crate) fn row_start<T>(plane: PlaneName, row: &[T], required: usize) -> Result<&[T], PlaneError> {
    let len = row.len();
    row.get(..required).ok_or(PlaneError::OutOfBounds { plane, len })
}

/// Checks that all rows are inside the buffer and do not overlap.
fn check(
    plane: PlaneName,
    len: usize,
    start: usize,
    stride: isize,
    row_len: usize,
    rows: usize,
) -> Result<(), PlaneError> {
    if row_len == 0 || rows == 0 {
        return Ok(());
    }
    // The stride of a single row does not matter.
    if rows > 1 && stride.unsigned_abs() < row_len {
        return Err(PlaneError::StrideTooSmall {
            plane,
            stride,
            required: row_len,
        });
    }

    // The other rows are between the first and the last one.
    let last = isize::try_from(rows - 1)
        .ok()
        .and_then(|rows| rows.checked_mul(stride))
        .and_then(|offset| start.checked_add_signed(offset));
    let end = last.and_then(|last| last.max(start).checked_add(row_len));
    match end {
        Some(end) if end <= len => Ok(()),
        _ => Err(PlaneError::OutOfBounds { plane, len }),
    }
}

/// Never wraps for a row that was checked.
fn row_offset(start: usize, stride: isize, y: usize) -> usize {
    let distance = y.wrapping_mul(stride.unsigned_abs());
    if stride < 0 {
        start.wrapping_sub(distance)
    } else {
        start.wrapping_add(distance)
    }
}
