//! Conversions of the parts of a large image that changed, on one or more threads.

use core::fmt;
use core::ops::Range;
use std::sync::{Mutex, PoisonError};

use crate::convert::{forward_part, Kernels};
use wide::i16x8;

use crate::error::{ConvertError, PlaneName};
use crate::picture::{split_pairs, Nv12};
use crate::plane::{
    check_plane, check_planes, Chroma, Plane, PlaneMut, Rect, Size, Yuv420, Yuv420Mut, Yuv444, Yuv444Mut,
    BYTES_PER_PIXEL,
};
use crate::scalar;
use crate::simd::{color_offsets, interleave, pack_pixels, Simd, BYTES, PIXELS};
use crate::yuv444;

/// The threads that a conversion can use.
///
/// This crate starts no thread: the caller has them, and can use the same ones for a video codec. The result does not
/// depend on their number.
///
/// # Examples
///
/// ```
/// use xmf_color::Threads;
///
/// // A pool would be faster than new threads each time.
/// let run = |work: &(dyn Fn() + Sync)| {
///     std::thread::scope(|scope| {
///         scope.spawn(work);
///         work();
///     });
/// };
/// let threads = Threads::new(&run);
/// # let _ = threads;
/// ```
#[derive(Clone, Copy)]
pub struct Threads<'a> {
    run: Option<&'a RunOnThreads<'a>>,
}

/// Runs a closure on several threads at the same time, and returns when all of them are done.
type RunOnThreads<'a> = dyn Fn(&(dyn Fn() + Sync)) + 'a;

impl<'a> Threads<'a> {
    /// Only the thread that calls.
    pub const NONE: Self = Self { run: None };

    /// Uses `run`, which calls the closure that it gets on as many threads as it wants, and returns when all of these calls
    /// have returned. The calls share the work, whatever their number is.
    ///
    /// It is not called for a small area, where waking up other threads takes longer than the work.
    #[must_use]
    pub fn new(run: &'a (dyn Fn(&(dyn Fn() + Sync)) + 'a)) -> Self {
        Self { run: Some(run) }
    }

    /// Calls `convert` for each item, on the threads if there is enough work. `pixels` is the size of all of it.
    pub(crate) fn share<T: Send>(
        self,
        pixels: usize,
        bands: impl Iterator<Item = T> + Send,
        convert: impl Fn(T) + Sync,
    ) {
        share(self.run.filter(|_| pixels >= MIN_SHARED_PIXELS), bands, convert);
    }
}

/// Calls `convert` for each item, on the threads of `run`.
fn share<T: Send>(run: Option<&RunOnThreads<'_>>, bands: impl Iterator<Item = T> + Send, convert: impl Fn(T) + Sync) {
    let Some(run) = run else {
        return bands.for_each(convert);
    };
    let bands = Mutex::new(bands);
    let take = || bands.lock().unwrap_or_else(PoisonError::into_inner).next();
    let work = || {
        while let Some(band) = take() {
            convert(band);
        }
    };
    run(&work);
    // All is done already, unless `run` did not call anything.
    work();
}

impl Default for Threads<'_> {
    fn default() -> Self {
        Self::NONE
    }
}

impl fmt::Debug for Threads<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.run.is_some() {
            "Threads(..)"
        } else {
            "Threads::NONE"
        })
    }
}

/// Converts parts of a YCbCr 4:2:0 image to BGRA, with an alpha of 255.
///
/// `src` and `dst` both start at the top left corner of the image. Only the pixels of the rectangles are written, also when
/// their edges are odd. They get what [`yuv420_to_bgra`](crate::yuv420_to_bgra) would write there. The rectangles can
/// overlap.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size, or when a rectangle is not inside it.
pub fn yuv420_to_bgra_rects(
    src: Yuv420<'_>,
    dst: &mut PlaneMut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    check_yuv420(size, (dst.data.len(), dst.stride), src)?;
    let work = Work::new(rects, size, threads)?;
    work.write_bgra(dst, |rect, line, out| {
        let (y, chroma) = (src.y.row(line), line / 2);
        yuv420_part_to_bgra(y, src.u.row(chroma), src.v.row(chroma), rect.x, out);
    });
    Ok(())
}

/// Converts parts of a YCbCr 4:2:0 image in NV12 to BGRA, with an alpha of 255.
///
/// Does the same as [`yuv420_to_bgra_rects`] otherwise. At an odd width, the last pair of U and V is for the last column.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size, or when a rectangle is not inside it.
pub fn nv12_to_bgra_rects(
    src: Nv12<'_>,
    dst: &mut PlaneMut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    if !size.is_empty() {
        let overflow = ConvertError::SizeOverflow { size };
        let bgra_row = size.width.checked_mul(BYTES_PER_PIXEL).ok_or(overflow)?;
        let (uv_row, uv_rows) = (size.width.div_ceil(2) * 2, size.height.div_ceil(2));
        for (name, buffer, row, rows) in [
            (PlaneName::Bgra, (dst.data.len(), dst.stride), bgra_row, size.height),
            (PlaneName::Y, (src.y.data.len(), src.y.stride), size.width, size.height),
            (PlaneName::Uv, (src.uv.data.len(), src.uv.stride), uv_row, uv_rows),
        ] {
            check_plane(name, buffer, row, rows, size)?;
        }
    }
    let work = Work::new(rects, size, threads)?;
    work.write_bgra(dst, |rect, line, out| {
        let (y, uv) = (src.y.row(line), src.uv.row(line / 2));
        nv12_part_to_bgra(&y[..rect.x + rect.width], uv, rect.x, out);
    });
    Ok(())
}

/// Converts parts of a YCbCr 4:4:4 image to BGRA, with an alpha of 255.
///
/// Does the same as [`yuv420_to_bgra_rects`] otherwise.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size, or when a rectangle is not inside it.
pub fn yuv444_to_bgra_rects(
    src: Yuv444<'_>,
    dst: &mut PlaneMut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    let Yuv444 { y, u, v } = src;
    check_planes(
        size,
        Chroma::Full,
        (dst.data.len(), dst.stride),
        (y.data.len(), y.stride),
        (u.data.len(), u.stride),
        (v.data.len(), v.stride),
    )?;
    let work = Work::new(rects, size, threads)?;
    work.write_bgra(dst, |rect, line, out| {
        let [y, u, v] = [y, u, v].map(|plane| &plane.row(line)[rect.x..][..rect.width]);
        yuv444::bgra_row(y, u, v, out);
    });
    Ok(())
}

/// Converts parts of a BGRA image to YCbCr 4:2:0.
///
/// `src` and `dst` both start at the top left corner of the image. As in
/// [`bgra_to_yuv420_rect`](crate::bgra_to_yuv420_rect), a rectangle with odd edges is first grown to whole 2x2 blocks, so
/// that the result is always what [`bgra_to_yuv420`](crate::bgra_to_yuv420) would write there. The rectangles can overlap.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size, or when a rectangle is not inside it.
pub fn bgra_to_yuv420_rects(
    src: Plane<'_>,
    dst: &mut Yuv420Mut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    let Yuv420Mut { y, u, v } = dst;
    check_planes(
        size,
        Chroma::Subsampled,
        (src.data.len(), src.stride),
        (y.data.len(), y.stride),
        (u.data.len(), u.stride),
        (v.data.len(), v.stride),
    )?;
    let work = Work::new(rects, size, threads)?;
    let (mut y, mut u, mut v) = (Rows::new(y), Rows::new(u), Rows::new(v));
    y.skip(work.first_row);
    u.skip(work.first_row / 2);
    v.skip(work.first_row / 2);
    let bands = work.bands().map(|band| {
        let chroma_rows = band.len().div_ceil(2);
        let planes = Yuv420Mut {
            y: y.take(band.len()),
            u: u.take(chroma_rows),
            v: v.take(chroma_rows),
        };
        (band, planes)
    });
    work.share(bands, |(band, mut planes)| {
        for rect in work.rects {
            let grown = rect.grow([2, 2], size);
            if let Some(part) = grown.rows_in(&band) {
                forward_part::<Simd>(src, &mut planes, band.start, part);
            }
        }
    });
    Ok(())
}

/// Converts parts of a BGRA image to YCbCr 4:4:4.
///
/// `src` and `dst` both start at the top left corner of the image. Only the samples of the rectangles are written, which can
/// overlap. They get what [`bgra_to_yuv444`](crate::bgra_to_yuv444) would write there.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size, or when a rectangle is not inside it.
pub fn bgra_to_yuv444_rects(
    src: Plane<'_>,
    dst: &mut Yuv444Mut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    let Yuv444Mut { y, u, v } = dst;
    check_planes(
        size,
        Chroma::Full,
        (src.data.len(), src.stride),
        (y.data.len(), y.stride),
        (u.data.len(), u.stride),
        (v.data.len(), v.stride),
    )?;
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
    work.share(bands, |(band, mut planes)| {
        for part in work.rects.iter().filter_map(|rect| rect.rows_in(&band)) {
            for line in part.rows() {
                let bgra = &src.row(line)[part.x * BYTES_PER_PIXEL..][..part.width * BYTES_PER_PIXEL];
                let [y, u, v] = &mut planes;
                let [y, u, v] = [y, u, v].map(|plane| &mut plane.row_mut(line - band.start)[part.x..][..part.width]);
                yuv444::yuv_row(bgra, y, u, v);
            }
        }
    });
    Ok(())
}

fn check_yuv420(size: Size, bgra: (usize, usize), Yuv420 { y, u, v }: Yuv420<'_>) -> Result<(), ConvertError> {
    check_planes(
        size,
        Chroma::Subsampled,
        bgra,
        (y.data.len(), y.stride),
        (u.data.len(), u.stride),
        (v.data.len(), v.stride),
    )
}

/// Converts the pixels of a row from `x`, for the length of `bgra`. The other rows start at the left edge of the image.
fn yuv420_part_to_bgra(y: &[u8], u: &[u8], v: &[u8], x: usize, bgra: &mut [u8]) {
    let (y, chroma) = (&y[x..][..bgra.len() / BYTES_PER_PIXEL], x / 2);
    // The second half of a block comes first if `x` is odd.
    let (first, y) = y.split_at(x % 2);
    let (first_bgra, bgra) = bgra.split_at_mut(first.len() * BYTES_PER_PIXEL);
    scalar::bgra_row(first, &u[chroma..], &v[chroma..], first_bgra);
    let chroma = (chroma + first.len())..(chroma + first.len() + y.len().div_ceil(2));
    Simd::bgra_row(y, &u[chroma.clone()], &v[chroma], bgra);
}

/// Converts the pixels of a row from `x`, up to the end of `y`. The rows start at the left edge of the image.
fn nv12_part_to_bgra(y: &[u8], uv: &[u8], x: usize, bgra: &mut [u8]) {
    // An odd column is the second one of its block.
    let first = (x % 2).min(y.len() - x);
    let (first_pixels, bgra) = bgra.split_at_mut(first * BYTES_PER_PIXEL);
    if first > 0 {
        let pixels = nv12_short_block(&y[x - 1..=x], &uv[x - 1..=x]);
        first_pixels.copy_from_slice(&pixels[BYTES_PER_PIXEL..2 * BYTES_PER_PIXEL]);
    }

    let y = &y[x + first..];
    let (y, last_y) = y.split_at(y.len() / PIXELS * PIXELS);
    let (uv, last_uv) = uv[x + first..].split_at(y.len());
    let (bgra, last_bgra) = bgra.split_at_mut(y.len() * BYTES_PER_PIXEL);
    let blocks = y.chunks_exact(PIXELS).zip(uv.chunks_exact(PIXELS));
    for ((y, uv), bgra) in blocks.zip(bgra.chunks_exact_mut(BYTES)) {
        bgra.copy_from_slice(&nv12_block(y, uv));
    }
    if !last_y.is_empty() {
        let pixels = nv12_short_block(last_y, &last_uv[..last_y.len().next_multiple_of(2)]);
        last_bgra.copy_from_slice(&pixels[..last_bgra.len()]);
    }
}

/// Converts less than 16 pixels. The rest of the result has no meaning.
fn nv12_short_block(y: &[u8], uv: &[u8]) -> [u8; BYTES] {
    let (mut luma, mut chroma) = ([0; PIXELS], [0; PIXELS]);
    luma[..y.len()].copy_from_slice(y);
    chroma[..uv.len()].copy_from_slice(uv);
    nv12_block(&luma, &chroma)
}

/// Converts 16 pixels.
#[inline]
fn nv12_block(y: &[u8], uv: &[u8]) -> [u8; BYTES] {
    let [[even, odd], [u, v]] = [y, uv].map(|row| {
        let mut samples = [0; PIXELS];
        samples.copy_from_slice(row);
        split_pairs(samples)
    });
    let middle = i16x8::splat(128);
    let [b, g, r] = color_offsets(u - middle, v - middle).map(|offset| interleave(even + offset, odd + offset));
    pack_pixels(b, g, r)
}

/// Rows that go to a thread at once. The views of AVC444 need a multiple of 16.
const BAND_ROWS: usize = 32;

/// With fewer pixels, a single thread is faster.
const MIN_SHARED_PIXELS: usize = 128 * 1024;

/// Rectangles that are all inside the image, and how to share them.
pub(crate) struct Work<'a> {
    pub(crate) rects: &'a [Rect],
    /// First row to convert, rounded down to a multiple of 16.
    pub(crate) first_row: usize,
    /// End of the last row to convert.
    pub(crate) end_row: usize,
    /// None if a single thread is enough.
    run: Option<&'a RunOnThreads<'a>>,
}

impl<'a> Work<'a> {
    pub(crate) fn new(rects: &'a [Rect], size: Size, threads: Threads<'a>) -> Result<Self, ConvertError> {
        let (mut first_row, mut end_row, mut pixels) = (usize::MAX, 0, 0usize);
        for rect in rects {
            rect.check(size)?;
            if rect.width > 0 && rect.height > 0 {
                first_row = first_row.min(rect.y);
                end_row = end_row.max(rect.y + rect.height);
                pixels = pixels.saturating_add(rect.width * rect.height);
            }
        }
        Ok(Self {
            rects,
            first_row: first_row.min(end_row) / 16 * 16,
            end_row: end_row.next_multiple_of(2),
            run: threads.run.filter(|_| pixels >= MIN_SHARED_PIXELS),
        })
    }

    /// The same work, down to this row at least.
    pub(crate) fn extend_to(self, end_row: usize) -> Self {
        Self {
            end_row: end_row.max(self.end_row),
            ..self
        }
    }

    /// Splits the rows. There is a single part for a single thread.
    pub(crate) fn bands(&self) -> impl Iterator<Item = Range<usize>> + Send {
        let (first, end) = (self.first_row, self.end_row);
        let rows = if self.run.is_some() {
            BAND_ROWS
        } else {
            (end - first).max(1)
        };
        (first..end)
            .step_by(rows)
            .map(move |start| start..end.min(start + rows))
    }

    /// Calls `convert` for each item, on the threads.
    pub(crate) fn share<T: Send>(&self, bands: impl Iterator<Item = T> + Send, convert: impl Fn(T) + Sync) {
        share(self.run, bands, convert);
    }

    /// Calls `convert` for each row of each rectangle, with the row and its pixels to write.
    fn write_bgra(&self, dst: &mut PlaneMut<'_>, convert: impl Fn(Rect, usize, &mut [u8]) + Sync) {
        let mut rows = Rows::new(dst);
        rows.skip(self.first_row);
        let bands = self.bands().map(|band| (band.clone(), rows.take(band.len())));
        self.share(bands, |(band, mut dst)| {
            for part in self.rects.iter().filter_map(|rect| rect.rows_in(&band)) {
                for line in part.rows() {
                    let row = dst.row_mut(line - band.start);
                    let out = &mut row[part.x * BYTES_PER_PIXEL..][..part.width * BYTES_PER_PIXEL];
                    convert(part, line, out);
                }
            }
        });
    }
}

/// Rows of a plane that are not given to a thread yet.
pub(crate) struct Rows<'a> {
    rest: &'a mut [u8],
    stride: usize,
}

impl<'a> Rows<'a> {
    pub(crate) fn new(plane: &'a mut PlaneMut<'_>) -> Self {
        Self {
            rest: plane.data,
            stride: plane.stride,
        }
    }

    pub(crate) fn skip(&mut self, rows: usize) {
        self.take(rows);
    }

    /// Removes the first rows. There are fewer at the end of the plane.
    pub(crate) fn take(&mut self, rows: usize) -> PlaneMut<'a> {
        let rest = core::mem::take(&mut self.rest);
        let len = rows.saturating_mul(self.stride).min(rest.len());
        let (data, rest) = rest.split_at_mut(len);
        self.rest = rest;
        PlaneMut {
            data,
            stride: self.stride,
        }
    }
}
