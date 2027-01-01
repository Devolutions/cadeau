//! From one picture to the two views.

use bytemuck::cast;
use std::sync::atomic::{AtomicBool, Ordering};
use wide::{i16x8, u8x16};

use super::{Avc444Layout, Avc444Mut};
use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_plane, Plane, Rect, Size, Yuv420Mut, BYTES_PER_PIXEL};
use crate::regions::{Rows, Threads, Work};
use crate::simd::{YuvBlock, BYTES, LOW_BYTES, PIXELS};

/// Converts parts of a BGRA picture to the views for an encoder.
///
/// `size` is the one of `src`. The views and `src` start at the top left corner of the frame. Where the views are larger,
/// the last column and the last row are repeated.
///
/// The samples of the views are for several pixels, so each rectangle is first grown to a multiple of 16 columns and
/// 2 rows. The result is always the one of the whole picture. The rectangles can overlap.
///
/// The luma of the main view is the one of [`bgra_to_yuv420`](crate::bgra_to_yuv420). Its chroma is not: this has the
/// average of the U and V of each block, while the other has those of the average color. Joining the views needs the first
/// one, to compute the sample that is in no view.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold its picture, when the size of the views is not possible, or when
/// a rectangle is not inside the frame.
pub fn bgra_to_avc444(
    src: Plane<'_>,
    size: Size,
    dst: &mut Avc444Mut<'_>,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    split::<false>(src, size, dst, rects, threads, |_, _| ())
}

/// Which views a rectangle has changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Avc444Changes {
    /// Some sample of the main view is new.
    pub main: bool,
    /// Some sample of the auxiliary view is new.
    pub auxiliary: bool,
}

/// Does the same as [`bgra_to_avc444`], and tells for each rectangle whether it changed something in the views.
///
/// The views have the last picture before. So the caller knows without another pass whether it has to encode them. For
/// example, a text in black and white changes nothing in the auxiliary view.
///
/// The result has an item for each rectangle, in the same order. If rectangles overlap, a change is only certain to be in
/// one of them.
///
/// # Errors
///
/// Fails as [`bgra_to_avc444`] does.
pub fn bgra_to_avc444_changes(
    src: Plane<'_>,
    size: Size,
    dst: &mut Avc444Mut<'_>,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<Vec<Avc444Changes>, ConvertError> {
    let changes: Vec<_> = rects.iter().map(|_| [(); 2].map(|()| AtomicBool::new(false))).collect();
    split::<true>(src, size, dst, rects, threads, |i, new| {
        for (total, changed) in changes[i].iter().zip([new.main, new.auxiliary]) {
            if changed {
                total.store(true, Ordering::Relaxed);
            }
        }
    })?;
    let changes = changes.into_iter().map(|[main, auxiliary]| Avc444Changes {
        main: main.into_inner(),
        auxiliary: auxiliary.into_inner(),
    });
    Ok(changes.collect())
}

/// Splits the parts. With `COMPARES`, `report` gets the changes of each rectangle, by its index, maybe several times.
fn split<const COMPARES: bool>(
    src: Plane<'_>,
    size: Size,
    dst: &mut Avc444Mut<'_>,
    rects: &[Rect],
    threads: Threads<'_>,
    report: impl Fn(usize, Avc444Changes) + Sync,
) -> Result<(), ConvertError> {
    dst.check(size)?;
    if !size.is_empty() {
        let overflow = ConvertError::SizeOverflow { size };
        let row_len = size.width.checked_mul(BYTES_PER_PIXEL).ok_or(overflow)?;
        let buffer = (src.data.len(), src.stride);
        check_plane(PlaneName::Bgra, buffer, row_len, size.height, size)?;
    }
    let work = Work::new(rects, size, threads)?;
    let (view_size, layout) = (dst.size, dst.layout);
    let work = if work.end_row >= size.height {
        work.extend_to(view_size.height)
    } else {
        // The second half of a macroblock has V in the first layout.
        let end = work.end_row.next_multiple_of(16);
        work.extend_to(end)
    };

    let mut main = dst.main.as_mut().map(|view| ViewRows::new(view, work.first_row));
    let mut auxiliary = dst.auxiliary.as_mut().map(|view| ViewRows::new(view, work.first_row));
    let bands = work.bands().map(|band| {
        let views = Avc444Mut {
            main: main.as_mut().map(|view| view.take(band.len())),
            auxiliary: auxiliary.as_mut().map(|view| view.take(band.len())),
            size: view_size,
            layout,
        };
        (band, views)
    });
    work.share(bands, |(band, mut views)| {
        for (i, rect) in work.rects.iter().enumerate() {
            let part = grow(*rect, size, view_size);
            if let Some(part) = part.rows_in(&band) {
                let changes = split_part::<COMPARES>(src, size, &mut views, band.start, part);
                report(i, changes);
            }
        }
    });
    Ok(())
}

/// Grows a rectangle of a frame to whole blocks of the views, with what is around the frame.
fn grow(rect: Rect, size: Size, view_size: Size) -> Rect {
    let mut rect = rect.grow([PIXELS, 2], size);
    if rect.width > 0 && rect.x + rect.width == size.width {
        rect.width = view_size.width - rect.x;
    }
    if rect.height > 0 && rect.y + rect.height == size.height {
        rect.height = view_size.height - rect.y;
    }
    rect
}

/// Rows of a view that are not given to a thread yet.
pub(super) struct ViewRows<'a> {
    y: Rows<'a>,
    u: Rows<'a>,
    v: Rows<'a>,
}

impl<'a> ViewRows<'a> {
    pub(super) fn new(view: &'a mut Yuv420Mut<'_>, first_row: usize) -> Self {
        let mut rows = Self {
            y: Rows::new(&mut view.y),
            u: Rows::new(&mut view.u),
            v: Rows::new(&mut view.v),
        };
        rows.take(first_row);
        rows
    }

    /// Removes an even number of rows.
    pub(super) fn take(&mut self, rows: usize) -> Yuv420Mut<'a> {
        Yuv420Mut {
            y: self.y.take(rows),
            u: self.u.take(rows / 2),
            v: self.v.take(rows / 2),
        }
    }
}

/// `views` start at the row `first_row`, which is a multiple of 16.
fn split_part<const COMPARES: bool>(
    src: Plane<'_>,
    size: Size,
    views: &mut Avc444Mut<'_>,
    first_row: usize,
    part: Rect,
) -> Avc444Changes {
    let mut main_writer = Writer::<COMPARES>::default();
    let mut auxiliary_writer = Writer::<COMPARES>::default();
    for line in part.rows().step_by(2) {
        let rows = [line, line + 1].map(|line| &src.row(line.min(size.height - 1))[..size.width * BYTES_PER_PIXEL]);
        let line = line - first_row;
        for x in (part.x..part.x + part.width).step_by(PIXELS) {
            let [top, bottom] = rows.map(
                |row| match row.get(x * BYTES_PER_PIXEL..(x + PIXELS) * BYTES_PER_PIXEL) {
                    Some(pixels) => YuvBlock::new(pixels),
                    None => YuvBlock::new(&pixels_at_edge(row, x)),
                },
            );
            if let Some(main) = &mut views.main {
                main_writer.write_main(main, x, line, top, bottom);
            }
            if let Some(auxiliary) = &mut views.auxiliary {
                match views.layout {
                    Avc444Layout::V1 => auxiliary_writer.write_v1(auxiliary, x, line, top, bottom),
                    Avc444Layout::V2 => auxiliary_writer.write_v2(auxiliary, views.size.width, x, line, top, bottom),
                }
            }
        }
    }
    Avc444Changes {
        main: main_writer.has_changes,
        auxiliary: auxiliary_writer.has_changes,
    }
}

/// The 16 pixels at column `x`, with the last one of the row for those after it.
#[cold]
pub(super) fn pixels_at_edge(row: &[u8], x: usize) -> [u8; BYTES] {
    let mut pixels = [0; BYTES];
    let last = row.len() / BYTES_PER_PIXEL - 1;
    for (x, pixel) in (x..).zip(pixels.chunks_exact_mut(BYTES_PER_PIXEL)) {
        pixel.copy_from_slice(&row[x.min(last) * BYTES_PER_PIXEL..][..BYTES_PER_PIXEL]);
    }
    pixels
}

#[inline]
pub(super) fn even(samples: u8x16) -> i16x8 {
    cast::<_, i16x8>(samples) & LOW_BYTES
}

#[inline]
pub(super) fn odd(samples: u8x16) -> i16x8 {
    let high_bytes: i16x8 = cast::<_, i16x8>(samples) >> 8;
    high_bytes & LOW_BYTES
}

/// Writes the samples of a view. With `COMPARES`, it finds whether they are new.
#[derive(Default)]
struct Writer<const COMPARES: bool> {
    has_changes: bool,
}

impl<const COMPARES: bool> Writer<COMPARES> {
    #[inline]
    fn write<const N: usize>(&mut self, dst: &mut [u8], samples: &[u8; N]) {
        let dst = &mut dst[..N];
        self.has_changes |= COMPARES && *dst != *samples;
        dst.copy_from_slice(samples);
    }

    /// Writes the first 8 values to a plane, and the others to the other one.
    #[inline]
    fn write_halves(&mut self, first: &mut [u8], second: &mut [u8], values: [i16x8; 2]) {
        let halves: [[u8; PIXELS / 2]; 2] = cast(u8x16::narrow_i16x8(values[0], values[1]));
        self.write(first, &halves[0]);
        self.write(second, &halves[1]);
    }

    #[inline]
    fn write_main(&mut self, view: &mut Yuv420Mut<'_>, x: usize, line: usize, top: YuvBlock, bottom: YuvBlock) {
        self.write(&mut view.y.row_mut(line)[x..], top.y.as_array_ref());
        self.write(&mut view.y.row_mut(line + 1)[x..], bottom.y.as_array_ref());
        let average = |top: u8x16, bottom: u8x16| -> i16x8 {
            (even(top) + odd(top) + even(bottom) + odd(bottom) + i16x8::splat(2)) >> 2
        };
        let averages = [average(top.u, bottom.u), average(top.v, bottom.v)];
        let (u, v) = (view.u.row_mut(line / 2), view.v.row_mut(line / 2));
        self.write_halves(&mut u[x / 2..], &mut v[x / 2..], averages);
    }

    #[inline]
    fn write_v1(&mut self, view: &mut Yuv420Mut<'_>, x: usize, line: usize, top: YuvBlock, bottom: YuvBlock) {
        let u_row = line / 16 * 16 + line % 16 / 2;
        self.write(&mut view.y.row_mut(u_row)[x..], bottom.u.as_array_ref());
        self.write(&mut view.y.row_mut(u_row + 8)[x..], bottom.v.as_array_ref());
        let (u, v) = (view.u.row_mut(line / 2), view.v.row_mut(line / 2));
        self.write_halves(&mut u[x / 2..], &mut v[x / 2..], [odd(top.u), odd(top.v)]);
    }

    #[inline]
    fn write_v2(
        &mut self,
        view: &mut Yuv420Mut<'_>,
        width: usize,
        x: usize,
        line: usize,
        top: YuvBlock,
        bottom: YuvBlock,
    ) {
        for (line, block) in [(line, top), (line + 1, bottom)] {
            let (u, v) = view.y.row_mut(line)[..width].split_at_mut(width / 2);
            self.write_halves(&mut u[x / 2..], &mut v[x / 2..], [odd(block.u), odd(block.v)]);
        }
        // Columns 0, 2, 4... of U and then of V, so that each lane has a sample for each plane.
        let columns = u8x16::narrow_i16x8(even(bottom.u), even(bottom.v));
        let planes: [[[u8; PIXELS / 4]; 2]; 2] = cast(u8x16::narrow_i16x8(even(columns), odd(columns)));
        for (plane, halves) in [&mut view.u, &mut view.v].into_iter().zip(planes) {
            let row = plane.row_mut(line / 2);
            for (start, samples) in [0, width / 4].into_iter().zip(halves) {
                self.write(&mut row[start + x / 4..], &samples);
            }
        }
    }
}
