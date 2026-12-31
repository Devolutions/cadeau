//! Makes images smaller.

use std::ops::RangeInclusive;

use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_plane, Plane, PlaneMut, Size, BYTES_PER_PIXEL};

/// Channels to compute: the alpha is always 255.
const COLORS: usize = 3;

/// Scales a BGRA image, for example to make a thumbnail. The alpha of the result is 255.
///
/// Each pixel is the mean of the area that it covers in the source, with the fractions of the pixels at its edges. No line of
/// the source is lost, however thin it is. This is meant for smaller sizes: larger ones are possible, but not smooth.
///
/// An empty destination is accepted, and does nothing.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of its size, or when only the source is empty.
pub fn scale_bgra(src: Plane<'_>, src_size: Size, dst: &mut PlaneMut<'_>, dst_size: Size) -> Result<(), ConvertError> {
    if dst_size.width == 0 || dst_size.height == 0 {
        return Ok(());
    }
    if src_size.width == 0 || src_size.height == 0 {
        return Err(ConvertError::EmptySource { size: src_size });
    }
    let src_row = checked_row((src.data.len(), src.stride), src_size)?;
    let dst_row = checked_row((dst.data.len(), dst.stride), dst_size)?;

    let columns: Vec<Area> = areas(src_size.width, dst_size.width).collect();
    // Means of the rows that a row of the result covers.
    let mut means = vec![0.0; src_row];
    for (line, area) in areas(src_size.height, dst_size.height).enumerate() {
        means.fill(0.0);
        for (source_line, weight) in area.weights() {
            let row = &src.data[source_line * src.stride..][..src_row];
            for (mean, value) in means.iter_mut().zip(row) {
                *mean += weight * f32::from(*value);
            }
        }
        let row = &mut dst.data[line * dst.stride..][..dst_row];
        for (pixel, area) in row.chunks_exact_mut(BYTES_PER_PIXEL).zip(&columns) {
            let mut color = [0.0; COLORS];
            let pixels = means[area.pixels.start() * BYTES_PER_PIXEL..].chunks_exact(BYTES_PER_PIXEL);
            for (source, (_, weight)) in pixels.zip(area.weights()) {
                for (sum, mean) in color.iter_mut().zip(source) {
                    *sum += weight * mean;
                }
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It saturates.
            let [b, g, r] = color.map(|sum| (sum + 0.5) as u8);
            pixel.copy_from_slice(&[b, g, r, 0xFF]);
        }
    }
    Ok(())
}

/// Checks a plane that is not empty. Returns the size of its rows in bytes.
fn checked_row(plane: (usize, usize), size: Size) -> Result<usize, ConvertError> {
    let row = size.width.checked_mul(BYTES_PER_PIXEL);
    let row = row.ok_or(ConvertError::SizeOverflow { size })?;
    check_plane(PlaneName::Bgra, plane, row, size.height, size)?;
    Ok(row)
}

/// Rows or columns of the source that one of the result covers.
#[derive(Debug, Clone, PartialEq)]
struct Area {
    pixels: RangeInclusive<usize>,
    /// Part of the result that comes from the first pixel, from the last one, and from each of the others.
    first: f32,
    last: f32,
    middle: f32,
}

impl Area {
    fn weights(&self) -> impl Iterator<Item = (usize, f32)> + '_ {
        self.pixels.clone().map(move |pixel| {
            let weight = if pixel == *self.pixels.start() {
                self.first
            } else if pixel == *self.pixels.end() {
                self.last
            } else {
                self.middle
            };
            (pixel, weight)
        })
    }
}

/// Divides `src` pixels into `dst` areas. None is zero.
fn areas(src: usize, dst: usize) -> impl Iterator<Item = Area> {
    // With this unit, all the edges are whole numbers: a pixel of the source has the length `dst`, and one of the result `src`.
    let (src, dst) = (src as u128, dst as u128);
    #[allow(clippy::cast_precision_loss)]
    let part = move |length: u128| length as f32 / src as f32;
    (0..dst).map(move |index| {
        let (start, end) = (index * src, (index + 1) * src);
        let (first, last) = (start / dst, (end - 1) / dst);
        #[allow(clippy::cast_possible_truncation)] // They are not above `src`.
        let pixels = first as usize..=last as usize;
        Area {
            pixels,
            first: part(end.min((first + 1) * dst) - start),
            last: part(end - last * dst),
            middle: part(dst),
        }
    })
}
