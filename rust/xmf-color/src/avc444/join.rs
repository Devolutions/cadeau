//! From the two views to one picture.

use core::ops::Range;

use bytemuck::cast;
use wide::{i16x8, CmpGt};

use super::{Avc444, Avc444Layout, ChromaFilter};
use crate::error::{ConvertError, PlaneName};
use crate::picture::{load_half, split_pairs, Picture420};
use crate::plane::{check_plane, PlaneMut, Rect, Size, Yuv444Mut, BYTES_PER_PIXEL};
use crate::regions::{Rows, Threads, Work};
use crate::simd::{color_offsets, interleave, pack_pixels, LOW_BYTES, PIXELS};

/// Joins both views, and converts parts of the picture to BGRA, with an alpha of 255.
///
/// `size` is the one of `dst`. The views and `dst` start at the top left corner of the frame. Only the pixels of the
/// rectangles are written, also when their edges are odd. The rectangles can overlap.
///
/// The views are [`Yuv420`](crate::Yuv420) or [`Nv12`](crate::Nv12).
///
/// A client calls this for the rectangles of an auxiliary view, with the last main view that it received. For those of a
/// main view alone, it calls [`yuv420_to_bgra_rects`](crate::yuv420_to_bgra_rects)
/// or [`nv12_to_bgra_rects`](crate::nv12_to_bgra_rects).
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold its picture, when the size of the views is not possible, or when
/// a rectangle is not inside the frame.
pub fn avc444_to_bgra<P: Picture420>(
    src: &Avc444<P>,
    filter: ChromaFilter,
    dst: &mut PlaneMut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    src.check(size)?;
    if !size.is_empty() {
        let overflow = ConvertError::SizeOverflow { size };
        let row_len = size.width.checked_mul(BYTES_PER_PIXEL).ok_or(overflow)?;
        let buffer = (dst.data.len(), dst.stride);
        check_plane(PlaneName::Bgra, buffer, row_len, size.height, size)?;
    }
    let work = Work::new(rects, size, threads)?;
    let mut rows = Rows::new(dst);
    rows.skip(work.first_row);
    let bands = work.bands().map(|band| (band.clone(), rows.take(band.len())));
    work.share(bands, |(band, mut dst)| {
        for part in work.rects.iter().filter_map(|rect| rect.rows_in(&band)) {
            let columns = part.x..part.x + part.width;
            for line in row_pairs(part) {
                let luma = [0, 1].map(|row| src.main.luma().row(line + row));
                let mut rows = pair_mut(&mut dst, line, part, band.start);
                join_rows(src, filter, line, &columns, |x, u, v| {
                    for (row, out) in rows.iter_mut().enumerate() {
                        if !out.is_empty() {
                            let pixels = convert(&luma[row][x..], u[row], v[row]);
                            write_part(out, &pixels, x, &columns);
                        }
                    }
                });
            }
        }
    });
    Ok(())
}

/// Joins parts of both views to a YCbCr 4:4:4 picture.
///
/// Does the same as [`avc444_to_bgra`] otherwise, which is faster than this and a conversion of the result.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold its picture, when the size of the views is not possible, or when
/// a rectangle is not inside the frame.
pub fn avc444_to_yuv444<P: Picture420>(
    src: &Avc444<P>,
    filter: ChromaFilter,
    dst: &mut Yuv444Mut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    src.check(size)?;
    let Yuv444Mut { y, u, v } = dst;
    if !size.is_empty() {
        for (name, plane) in [(PlaneName::Y, &*y), (PlaneName::U, u), (PlaneName::V, v)] {
            check_plane(name, (plane.data.len(), plane.stride), size.width, size.height, size)?;
        }
    }
    let work = Work::new(rects, size, threads)?;
    let mut planes = [y, u, v].map(|plane| {
        let mut rows = Rows::new(plane);
        rows.skip(work.first_row);
        rows
    });
    let bands = work.bands().map(|band| {
        let [y, u, v] = &mut planes;
        (band.clone(), [y, u, v].map(|plane| plane.take(band.len())))
    });
    work.share(bands, |(band, [mut y, mut u, mut v])| {
        for part in work.rects.iter().filter_map(|rect| rect.rows_in(&band)) {
            let columns = part.x..part.x + part.width;
            for line in part.rows() {
                let luma = &src.main.luma().row(line)[columns.clone()];
                y.row_mut(line - band.start)[columns.clone()].copy_from_slice(luma);
            }
            for line in row_pairs(part) {
                let mut u_rows = pair_mut(&mut u, line, part, band.start);
                let mut v_rows = pair_mut(&mut v, line, part, band.start);
                join_rows(src, filter, line, &columns, |x, u, v| {
                    for (rows, samples) in [(&mut u_rows, u), (&mut v_rows, v)] {
                        for (out, samples) in rows.iter_mut().zip(samples) {
                            if !out.is_empty() {
                                write_part(out, &samples.to_bytes(), x, &columns);
                            }
                        }
                    }
                });
            }
        }
    });
    Ok(())
}

/// The first row of each pair of rows that has pixels of a rectangle.
fn row_pairs(part: Rect) -> impl Iterator<Item = usize> {
    (part.y / 2 * 2..part.y + part.height).step_by(2)
}

/// Two rows of a plane that starts at the row `first_row` of the frame. A row that is not in the rectangle is empty.
fn pair_mut<'a>(plane: &'a mut PlaneMut<'_>, line: usize, part: Rect, first_row: usize) -> [&'a mut [u8]; 2] {
    let rows = part.rows();
    match (rows.contains(&line), rows.contains(&(line + 1))) {
        (true, true) => {
            let stride = plane.stride;
            let (top, bottom) = plane.row_mut(line - first_row).split_at_mut(stride);
            [top, bottom]
        }
        (true, false) => [plane.row_mut(line - first_row), &mut []],
        (false, _) => [&mut [], plane.row_mut(line + 1 - first_row)],
    }
}

/// Writes 16 pixels at column `x`, but only those in these columns.
#[inline]
fn write_part<const N: usize>(row: &mut [u8], pixels: &[u8; N], x: usize, columns: &Range<usize>) {
    let len = N / PIXELS;
    if x >= columns.start && x + PIXELS <= columns.end {
        row[x * len..][..N].copy_from_slice(pixels);
    } else {
        let (start, end) = (x.max(columns.start), columns.end.min(x + PIXELS));
        row[start * len..end * len].copy_from_slice(&pixels[(start - x) * len..(end - x) * len]);
    }
}

/// 16 samples of a row of U or V, or 16 pixels of Y.
#[derive(Clone, Copy)]
struct Samples {
    even: i16x8,
    odd: i16x8,
}

impl Samples {
    #[inline]
    fn from_bytes(bytes: &[u8]) -> Self {
        let mut samples = [0; PIXELS];
        samples.copy_from_slice(&bytes[..PIXELS]);
        let [even, odd] = split_pairs(samples);
        Self { even, odd }
    }

    #[inline]
    fn to_bytes(self) -> [u8; PIXELS] {
        let odd: i16x8 = self.odd << 8;
        cast(self.even | odd)
    }
}

/// Converts 16 pixels to BGRA.
#[inline]
fn convert(luma: &[u8], u: Samples, v: Samples) -> [u8; PIXELS * BYTES_PER_PIXEL] {
    let luma = Samples::from_bytes(luma);
    let middle = i16x8::splat(128);
    let even = color_offsets(u.even - middle, v.even - middle);
    let odd = color_offsets(u.odd - middle, v.odd - middle);
    let color = |i: usize| interleave(luma.even + even[i], luma.odd + odd[i]);
    pack_pixels(color(0), color(1), color(2))
}

/// What the auxiliary view has of U or V, for 16 columns and 2 rows.
struct Rest {
    top_odd: i16x8,
    bottom: Samples,
}

/// Two rows of an auxiliary view.
trait AuxiliaryRows {
    /// The samples of U and V for 16 columns, from a multiple of 16.
    fn rest(&self, x: usize) -> [Rest; 2];
}

struct RowsV1<'a, P: Picture420> {
    top_odd: P::Row,
    /// U and V.
    bottom: [&'a [u8]; 2],
}

impl<P: Picture420> AuxiliaryRows for RowsV1<'_, P> {
    #[inline]
    fn rest(&self, x: usize) -> [Rest; 2] {
        let [u, v] = P::load(self.top_odd, x / 2);
        let [u_row, v_row] = self.bottom;
        [(u, u_row), (v, v_row)].map(|(top_odd, bottom)| Rest {
            top_odd,
            bottom: Samples::from_bytes(&bottom[x..]),
        })
    }
}

struct RowsV2<'a, P: Picture420> {
    top_odd: &'a [u8],
    bottom_odd: &'a [u8],
    /// Columns 0, 4, 8... in the first plane, and columns 2, 6, 10... in the second one.
    bottom_even: P::Row,
    width: usize,
}

impl<P: Picture420> AuxiliaryRows for RowsV2<'_, P> {
    #[inline]
    fn rest(&self, x: usize) -> [Rest; 2] {
        [0, self.width / 2].map(|start| Rest {
            top_odd: load_half(&self.top_odd[start + x / 2..]),
            bottom: Samples {
                even: P::load_pairs(self.bottom_even, start / 2 + x / 4),
                odd: load_half(&self.bottom_odd[start + x / 2..]),
            },
        })
    }
}

/// Calls `write` with each column that is a multiple of 16, and the U and V of 16 columns and 2 rows from there.
#[inline]
fn join_rows<P: Picture420>(
    src: &Avc444<P>,
    filter: ChromaFilter,
    line: usize,
    columns: &Range<usize>,
    write: impl FnMut(usize, [Samples; 2], [Samples; 2]),
) {
    let averages = src.main.chroma(line / 2);
    let least = i16x8::splat(filter.least_difference());
    let (luma, chroma) = (src.auxiliary.luma(), src.auxiliary.chroma(line / 2));
    match src.layout {
        Avc444Layout::V1 => {
            let u_row = line / 16 * 16 + line % 16 / 2;
            let rows = RowsV1::<P> {
                top_odd: chroma,
                bottom: [luma.row(u_row), luma.row(u_row + 8)],
            };
            join_blocks::<P, _>(averages, &rows, least, columns, write);
        }
        Avc444Layout::V2 => {
            let rows = RowsV2::<P> {
                top_odd: luma.row(line),
                bottom_odd: luma.row(line + 1),
                bottom_even: chroma,
                width: src.size.width,
            };
            join_blocks::<P, _>(averages, &rows, least, columns, write);
        }
    }
}

#[inline]
fn join_blocks<P: Picture420, R: AuxiliaryRows>(
    averages: P::Row,
    rows: &R,
    least: i16x8,
    columns: &Range<usize>,
    mut write: impl FnMut(usize, [Samples; 2], [Samples; 2]),
) {
    for x in (columns.start / PIXELS * PIXELS..columns.end).step_by(PIXELS) {
        let ([u_average, v_average], [u_rest, v_rest]) = (P::load(averages, x / 2), rows.rest(x));
        let [u, v] = [(u_average, u_rest), (v_average, v_rest)].map(|(average, Rest { top_odd, bottom })| {
            let others = top_odd + bottom.even + bottom.odd;
            let quadruple: i16x8 = average << 2;
            let restored = (quadruple - others).max(i16x8::ZERO).min(LOW_BYTES);
            let is_close = least.cmp_gt((restored - average).abs());
            let top = Samples {
                even: is_close.blend(average, restored),
                odd: top_odd,
            };
            [top, bottom]
        });
        write(x, u, v);
    }
}
