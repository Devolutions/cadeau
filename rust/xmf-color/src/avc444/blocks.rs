//! From one picture to the two views, for an encoder that knows which blocks it needs.

use bytemuck::cast;
use wide::{i16x8, u64x2, u8x16, CmpGt};

use super::split::{even, odd, pixels_at_edge, ViewRows};
use super::{Avc444Layout, Avc444Mut};
use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_plane, Plane, Size, Yuv420Mut, BYTES_PER_PIXEL};
use crate::regions::Threads;
use crate::simd::{YuvBlock, BYTES, PIXELS};

/// Width and height of a block.
const BLOCK: usize = PIXELS;

/// Rows of blocks that go to a thread at once.
const BAND_BLOCKS: usize = 2;

/// Largest difference between a sample and the average of its 2x2 pixels that nobody sees.
const SAME: i16 = 1;

/// A block of 16x16 pixels, for [`bgra_to_avc444_blocks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Avc444Block {
    /// Whether to convert the block. The caller sets it. Nothing else changes in the other blocks.
    pub is_selected: bool,
    /// Some sample of the main view is new.
    pub main: bool,
    /// Some sample of the auxiliary view is new.
    pub auxiliary: bool,
    /// The main view alone shows other colors: some pixel has a U or V that is more than 1 away from the average of its
    /// 2x2 pixels. This is about the whole block, not only about what is new, and needs an auxiliary view.
    ///
    /// The first of the 2x2 pixels does not count, since no view has it.
    pub has_details: bool,
}

/// Converts the selected blocks of a BGRA picture to the views, and tells what is new in each one.
///
/// It writes what [`bgra_to_avc444_changes`](crate::bgra_to_avc444_changes) would for these blocks. It is faster for many of
/// them, and does not write where nothing is new.
///
/// `blocks` has the blocks of the frame, row by row. Those at the right and at the bottom can have fewer than 16x16 pixels. They
/// also have what is around the frame in the views, where the last column and the last row are repeated.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold its picture, when the size of the views is not possible, or when
/// `blocks` does not have the number of blocks of the frame.
pub fn bgra_to_avc444_blocks(
    src: Plane<'_>,
    size: Size,
    dst: &mut Avc444Mut<'_>,
    blocks: &mut [Avc444Block],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    dst.check(size)?;
    let columns = size.width.div_ceil(BLOCK);
    // The views have room for the blocks, so this is far from the integer limit.
    let required = columns * size.height.div_ceil(BLOCK);
    if blocks.len() != required {
        return Err(ConvertError::BlockCount {
            len: blocks.len(),
            required,
        });
    }
    if size.is_empty() {
        return Ok(());
    }
    let overflow = ConvertError::SizeOverflow { size };
    let row_len = size.width.checked_mul(BYTES_PER_PIXEL).ok_or(overflow)?;
    let buffer = (src.data.len(), src.stride);
    check_plane(PlaneName::Bgra, buffer, row_len, size.height, size)?;

    let count = blocks.iter().filter(|block| block.is_selected).count();
    let (view_size, layout) = (dst.size, dst.layout);
    let mut main = dst.main.as_mut().map(|view| ViewRows::new(view, 0));
    let mut auxiliary = dst.auxiliary.as_mut().map(|view| ViewRows::new(view, 0));
    let bands = blocks
        .chunks_mut(columns * BAND_BLOCKS)
        .enumerate()
        .map(|(i, blocks)| {
            let first_row = i * BAND_BLOCKS * BLOCK;
            let end = first_row + BAND_BLOCKS * BLOCK;
            // The last one also has the rows below the frame.
            let end = if end >= size.height { view_size.height } else { end };
            let band = Band {
                src,
                size,
                first_row,
                end_row: end,
                main: main.as_mut().map(|view| view.take(end - first_row)),
                auxiliary: auxiliary.as_mut().map(|view| view.take(end - first_row)),
                view_width: view_size.width,
            };
            (band, blocks)
        })
        .filter(|(_, blocks)| blocks.iter().any(|block| block.is_selected));
    threads.share(count * BLOCK * BLOCK, bands, |(mut band, blocks)| {
        match (&band.auxiliary, layout) {
            (None, _) => band.convert::<NO_AUXILIARY>(blocks, columns),
            (Some(_), Avc444Layout::V1) => band.convert::<V1>(blocks, columns),
            (Some(_), Avc444Layout::V2) => band.convert::<V2>(blocks, columns),
        }
    });
    Ok(())
}

// What the auxiliary view is.
const NO_AUXILIARY: u8 = 0;
const V1: u8 = 1;
const V2: u8 = 2;

/// Some rows of the picture, and the same rows of the views.
struct Band<'a> {
    src: Plane<'a>,
    size: Size,
    first_row: usize,
    /// This can be below the frame.
    end_row: usize,
    main: Option<Yuv420Mut<'a>>,
    auxiliary: Option<Yuv420Mut<'a>>,
    view_width: usize,
}

impl Band<'_> {
    fn convert<const AUXILIARY: u8>(&mut self, blocks: &mut [Avc444Block], columns: usize) {
        for block in blocks.iter_mut().filter(|block| block.is_selected) {
            (block.main, block.auxiliary, block.has_details) = (false, false, false);
        }
        let last = blocks.len() / columns - 1;
        for line in (self.first_row..self.end_row).step_by(2) {
            let row = (line - self.first_row) / BLOCK;
            let blocks = &mut blocks[row.min(last) * columns..][..columns];
            // The rows below are not in the block, although they are written with it.
            self.convert_rows::<AUXILIARY>(line, blocks, row <= last);
        }
    }

    /// Converts two rows, as they come in the memory.
    fn convert_rows<const AUXILIARY: u8>(&mut self, line: usize, blocks: &mut [Avc444Block], is_inside: bool) {
        let Size { width, height } = self.size;
        let [top, bottom] = [line, line + 1].map(|line| {
            let row = self.src.row(line.min(height - 1));
            &row[..width * BYTES_PER_PIXEL]
        });
        let line = line - self.first_row;
        let mut main = self
            .main
            .as_mut()
            .map(|view| MainRows::new(view, line, self.view_width));
        let mut auxiliary = self.auxiliary.as_mut().map(|view| {
            if AUXILIARY == V1 {
                AuxiliaryRows::v1(view, line, self.view_width)
            } else {
                AuxiliaryRows::v2(view, line, self.view_width)
            }
        });
        let mut convert = |x: usize, rows: [&[u8]; 2], block: &mut Avc444Block, is_inside: bool| {
            let [top, bottom] = rows.map(YuvBlock::new);
            let [u, v] = [(top.u, bottom.u), (top.v, bottom.v)].map(|(top, bottom)| Samples {
                top: [even(top), odd(top)],
                bottom: [even(bottom), odd(bottom)],
            });
            let averages = [u.average(), v.average()];
            if let Some(main) = &mut main {
                let chroma = u8x16::narrow_i16x8(averages[0], averages[1]);
                block.main |= main.write(x, [top.y, bottom.y, chroma]);
            }
            if let Some(auxiliary) = &mut auxiliary {
                let top_odd = u8x16::narrow_i16x8(u.top[1], v.top[1]);
                block.auxiliary |= if AUXILIARY == V1 {
                    auxiliary.write_v1(x, [bottom.u, bottom.v, top_odd])
                } else {
                    let bottom_odd = u8x16::narrow_i16x8(u.bottom[1], v.bottom[1]);
                    let bottom_even = u8x16::narrow_i16x8(u.bottom[0], v.bottom[0]);
                    // Columns 0, 4, 8... of U and then of V, and the others.
                    let bottom_even = u8x16::narrow_i16x8(even(bottom_even), odd(bottom_even));
                    auxiliary.write_v2(x, [top_odd, bottom_odd, bottom_even])
                };
                let distance = u.distance(averages[0]).max(v.distance(averages[1]));
                block.has_details |= is_inside && is_any(distance.cmp_gt(i16x8::splat(SAME)));
            }
        };

        let whole = width / BLOCK;
        let rows = top.chunks_exact(BYTES).zip(bottom.chunks_exact(BYTES));
        for (i, (block, (top, bottom))) in blocks.iter_mut().zip(rows).enumerate() {
            if block.is_selected {
                convert(i * BLOCK, [top, bottom], block, is_inside);
            }
        }
        // The pixels that are left, and what is right of the frame.
        let last = blocks.len() - 1;
        if blocks[last].is_selected {
            for x in (whole * BLOCK..self.view_width).step_by(BLOCK) {
                let rows = [top, bottom].map(|row| pixels_at_edge(row, x));
                let is_inside = is_inside && x < blocks.len() * BLOCK;
                convert(x, [&rows[0], &rows[1]], &mut blocks[last], is_inside);
            }
        }
    }
}

/// U or V of 16 columns and 2 rows: the even columns and then the odd ones.
struct Samples {
    top: [i16x8; 2],
    bottom: [i16x8; 2],
}

impl Samples {
    /// The averages of 2x2 pixels.
    #[inline]
    fn average(&self) -> i16x8 {
        (self.top[0] + self.top[1] + self.bottom[0] + self.bottom[1] + i16x8::splat(2)) >> 2
    }

    /// The largest distance from the average, without the first of the 2x2 pixels.
    #[inline]
    fn distance(&self, average: i16x8) -> i16x8 {
        let [even, odd] = self.bottom;
        let highest = self.top[1].max(even).max(odd);
        let lowest = self.top[1].min(even).min(odd);
        (highest - average).max(average - lowest)
    }
}

#[inline]
fn is_any(bits: i16x8) -> bool {
    let [low, high]: [u64; 2] = cast(bits);
    low | high != 0
}

/// Whether some of these bytes differ.
#[inline]
fn differs(old: [u8x16; 3], new: [u8x16; 3]) -> bool {
    is_any(cast((old[0] ^ new[0]) | (old[1] ^ new[1]) | (old[2] ^ new[2])))
}

#[inline]
fn load(samples: &[u8]) -> u8x16 {
    let mut bytes = [0; PIXELS];
    bytes.copy_from_slice(&samples[..PIXELS]);
    cast(bytes)
}

/// Loads 8 samples from each of two places.
#[inline]
fn load_halves(first: &[u8], second: &[u8]) -> u8x16 {
    let half = |samples: &[u8]| {
        let mut bytes = [0; PIXELS / 2];
        bytes.copy_from_slice(&samples[..PIXELS / 2]);
        u64::from_ne_bytes(bytes)
    };
    cast(u64x2::new([half(first), half(second)]))
}

#[inline]
fn store_halves(first: &mut [u8], second: &mut [u8], samples: u8x16) {
    let halves: [[u8; PIXELS / 2]; 2] = cast(samples);
    first[..PIXELS / 2].copy_from_slice(&halves[0]);
    second[..PIXELS / 2].copy_from_slice(&halves[1]);
}

/// Two rows of Y of the main view, and those of U and V.
struct MainRows<'a> {
    luma: [&'a mut [u8]; 2],
    chroma: [&'a mut [u8]; 2],
}

impl<'a> MainRows<'a> {
    fn new(view: &'a mut Yuv420Mut<'_>, line: usize, width: usize) -> Self {
        let stride = view.y.stride;
        let (top, bottom) = view.y.row_mut(line).split_at_mut(stride);
        Self {
            luma: [&mut top[..width], &mut bottom[..width]],
            chroma: [&mut view.u, &mut view.v].map(|plane| &mut plane.row_mut(line / 2)[..width / 2]),
        }
    }

    /// Writes both rows of Y, and 8 samples of U and then of V. Returns whether something was new.
    #[inline]
    fn write(&mut self, x: usize, new: [u8x16; 3]) -> bool {
        let [top, bottom] = &mut self.luma;
        let [u, v] = &mut self.chroma;
        let (top, bottom) = (&mut top[x..][..PIXELS], &mut bottom[x..][..PIXELS]);
        let (u, v) = (&mut u[x / 2..][..PIXELS / 2], &mut v[x / 2..][..PIXELS / 2]);
        let is_new = differs([load(top), load(bottom), load_halves(u, v)], new);
        if is_new {
            top.copy_from_slice(new[0].as_array_ref());
            bottom.copy_from_slice(new[1].as_array_ref());
            store_halves(u, v, new[2]);
        }
        is_new
    }
}

/// The rows of the auxiliary view that have U and V of two rows of the picture.
struct AuxiliaryRows<'a> {
    /// For V1, those of U and V. For V2, both halves of the first row and then of the second one.
    luma: [[&'a mut [u8]; 2]; 2],
    /// Both halves of each plane for V2. The second ones are empty for V1.
    chroma: [[&'a mut [u8]; 2]; 2],
}

impl<'a> AuxiliaryRows<'a> {
    fn v1(view: &'a mut Yuv420Mut<'_>, line: usize, width: usize) -> Self {
        let (stride, u_row) = (view.y.stride, line / 16 * 16 + line % 16 / 2);
        let (u, v) = view.y.row_mut(u_row).split_at_mut(8 * stride);
        Self {
            luma: [[&mut u[..width], &mut []], [&mut v[..width], &mut []]],
            chroma: [&mut view.u, &mut view.v].map(|plane| [&mut plane.row_mut(line / 2)[..width / 2], &mut []]),
        }
    }

    fn v2(view: &'a mut Yuv420Mut<'_>, line: usize, width: usize) -> Self {
        let halves = |row: &'a mut [u8], width: usize| -> [&'a mut [u8]; 2] {
            let (first, second) = row[..width].split_at_mut(width / 2);
            [first, second]
        };
        let stride = view.y.stride;
        let (top, bottom) = view.y.row_mut(line).split_at_mut(stride);
        Self {
            luma: [halves(top, width), halves(bottom, width)],
            chroma: [&mut view.u, &mut view.v].map(|plane| halves(plane.row_mut(line / 2), width / 2)),
        }
    }

    #[inline]
    fn write_v1(&mut self, x: usize, new: [u8x16; 3]) -> bool {
        let [[top, _], [bottom, _]] = &mut self.luma;
        let [[u, _], [v, _]] = &mut self.chroma;
        let (top, bottom) = (&mut top[x..][..PIXELS], &mut bottom[x..][..PIXELS]);
        let (u, v) = (&mut u[x / 2..][..PIXELS / 2], &mut v[x / 2..][..PIXELS / 2]);
        let is_new = differs([load(top), load(bottom), load_halves(u, v)], new);
        if is_new {
            top.copy_from_slice(new[0].as_array_ref());
            bottom.copy_from_slice(new[1].as_array_ref());
            store_halves(u, v, new[2]);
        }
        is_new
    }

    #[inline]
    fn write_v2(&mut self, x: usize, new: [u8x16; 3]) -> bool {
        const QUARTER: usize = PIXELS / 4;
        let [[top_u, top_v], [bottom_u, bottom_v]] = &mut self.luma;
        let [top_u, top_v] = [&mut top_u[x / 2..], &mut top_v[x / 2..]];
        let [bottom_u, bottom_v] = [&mut bottom_u[x / 2..], &mut bottom_v[x / 2..]];
        let [[a, b], [c, d]] = &mut self.chroma;
        let quarters = [a, b, c, d].map(|half| &mut half[x / 4..][..QUARTER]);
        let mut old = [[0; QUARTER]; 4];
        for (old, quarter) in old.iter_mut().zip(&quarters) {
            old.copy_from_slice(quarter);
        }
        let old = [load_halves(top_u, top_v), load_halves(bottom_u, bottom_v), cast(old)];
        let is_new = differs(old, new);
        if is_new {
            store_halves(top_u, top_v, new[0]);
            store_halves(bottom_u, bottom_v, new[1]);
            let samples: [[u8; QUARTER]; 4] = cast(new[2]);
            for (quarter, samples) in quarters.into_iter().zip(samples) {
                quarter.copy_from_slice(&samples);
            }
        }
        is_new
    }
}
