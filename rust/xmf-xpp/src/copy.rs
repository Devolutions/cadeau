use crate::error::{PlaneError, PlaneName};
use crate::plane::{pixel_row_len, Plane, PlaneMut};
use crate::Size;

/// Copies a rectangle of pixels from one image to another.
///
/// If the strides have opposite signs, the rectangle is flipped vertically.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold the rectangle.
pub fn copy_rect(src: Plane<'_, u8>, dst: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    let row_len = pixel_row_len(size.width);
    src.check(PlaneName::Source, row_len, size.height)?;
    dst.check(PlaneName::Destination, row_len, size.height)?;

    if row_len == 0 {
        return Ok(());
    }
    for y in 0..size.height {
        dst.row_mut(y, row_len).copy_from_slice(src.row(y, row_len));
    }
    Ok(())
}

/// Copies a rectangle of pixels to another place in the same image, even if they overlap.
///
/// `src_start` and `dst_start` are the indices in `data` of the top left pixel of each rectangle.
///
/// # Errors
///
/// Fails without writing anything when the image cannot hold both rectangles.
pub fn move_rect(
    data: &mut [u8],
    stride: isize,
    src_start: usize,
    dst_start: usize,
    size: Size,
) -> Result<(), PlaneError> {
    let row_len = pixel_row_len(size.width);
    let plane = |start| Plane {
        data: &*data,
        start,
        stride,
    };
    plane(src_start).check(PlaneName::Source, row_len, size.height)?;
    plane(dst_start).check(PlaneName::Destination, row_len, size.height)?;

    if row_len == 0 {
        return Ok(());
    }
    // Read each row before it is overwritten: go through memory in the direction opposite to the move.
    let moves_to_lower_address = src_start > dst_start;
    let from_top = moves_to_lower_address == (stride >= 0);
    let distance = stride.unsigned_abs();
    for index in 0..size.height {
        let y = if from_top { index } else { size.height - 1 - index };
        // Checked above for all rows.
        let offset = y * distance;
        let row = |start: usize| if stride < 0 { start - offset } else { start + offset };
        let src = row(src_start);
        data.copy_within(src..src + row_len, row(dst_start));
    }
    Ok(())
}
