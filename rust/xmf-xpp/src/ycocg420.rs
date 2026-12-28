use bytemuck::cast;
use wide::{i16x8, i32x4, i32x8, u8x16};

use crate::error::{PlaneError, PlaneName};
use crate::pixels::{load_bgr, pad, store_bgr, write, LANES, OPAQUE};
use crate::plane::{pixel_row_len, Plane, PlaneMut, BYTES_PER_PIXEL};
use crate::ycocg::from_bgr;
use crate::Size;

/// Pixels converted at once, which share 8 samples of Co and Cg.
const PIXELS: usize = 2 * LANES;

/// Size of these pixels in bytes.
const BYTES: usize = PIXELS * BYTES_PER_PIXEL;

/// Converts BGRA to 8-bit YCoCg 4:2:0. The planes are Y, Co and Cg.
///
/// Co and Cg have one sample per 2x2 block of pixels, so their size is half the image size, rounded
/// down. At an odd size, the last column or row only has Y. The alpha is ignored.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn bgra_to_ycocg420(src: Plane<'_, u8>, dst: &mut [PlaneMut<'_, u8>; 3], size: Size) -> Result<(), PlaneError> {
    let Size { width, height } = size;
    let row_len = pixel_row_len(width);
    let (blocks, block_rows) = (width / 2, height / 2);
    let [luma, co, cg] = dst;
    src.check(PlaneName::Source, row_len, height)?;
    luma.check(PlaneName::Y, width, height)?;
    co.check(PlaneName::Co, blocks, block_rows)?;
    cg.check(PlaneName::Cg, blocks, block_rows)?;

    if width == 0 {
        return Ok(());
    }
    for y in 0..height {
        luma_row(src.row(y, row_len), luma.row_mut(y, width));
    }
    if blocks == 0 {
        return Ok(());
    }
    for y in 0..block_rows {
        // Drops the last column of an odd width.
        let [top, bottom] = [2 * y, 2 * y + 1].map(|y| &src.row(y, row_len)[..blocks * 2 * BYTES_PER_PIXEL]);
        chroma_row(top, bottom, co.row_mut(y, blocks), cg.row_mut(y, blocks));
    }
    Ok(())
}

/// Converts 8-bit YCoCg 4:2:0 planes, in the order Y, Co and Cg, to BGRA with an alpha of 255.
///
/// The size of Co and Cg is half the image size, rounded down. At an odd size, the last column or
/// row has no Co and Cg, so it is not converted: its pixels are left as they were.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold the pixels to convert.
pub fn ycocg420_to_bgra(src: [Plane<'_, u8>; 3], dst: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    let (blocks, block_rows) = (size.width / 2, size.height / 2);
    let (width, height) = (blocks * 2, block_rows * 2);
    let row_len = pixel_row_len(width);
    let [luma, co, cg] = src;
    luma.check(PlaneName::Y, width, height)?;
    co.check(PlaneName::Co, blocks, block_rows)?;
    cg.check(PlaneName::Cg, blocks, block_rows)?;
    dst.check(PlaneName::Destination, row_len, height)?;

    if width == 0 {
        return Ok(());
    }
    for y in 0..height {
        let (co, cg) = (co.row(y / 2, blocks), cg.row(y / 2, blocks));
        bgra_row(luma.row(y, width), co, cg, dst.row_mut(y, row_len));
    }
    Ok(())
}

fn luma_row(bgra: &[u8], luma: &mut [u8]) {
    let mut bgra = bgra.chunks_exact(BYTES);
    let mut luma = luma.chunks_exact_mut(PIXELS);
    for (bgra, luma) in bgra.by_ref().zip(luma.by_ref()) {
        write(luma, &luma_block(bgra));
    }

    let luma = luma.into_remainder();
    if !luma.is_empty() {
        write(luma, &luma_block(bgra.remainder()));
    }
}

#[inline]
fn luma_block(bgra: &[u8]) -> [u8; PIXELS] {
    let [low, high] = load_ycocg(bgra).map(|[luma, _, _]| luma);
    u8x16::narrow_i16x8(low, high).to_array()
}

fn chroma_row(top: &[u8], bottom: &[u8], co: &mut [u8], cg: &mut [u8]) {
    let mut bgra = (top.chunks_exact(BYTES), bottom.chunks_exact(BYTES));
    let mut planes = (co.chunks_exact_mut(LANES), cg.chunks_exact_mut(LANES));
    let blocks = bgra.0.by_ref().zip(bgra.1.by_ref());
    for ((top, bottom), (co, cg)) in blocks.zip(planes.0.by_ref().zip(planes.1.by_ref())) {
        let block = chroma_block(top, bottom);
        write(co, &block[0]);
        write(cg, &block[1]);
    }

    let (co, cg) = (planes.0.into_remainder(), planes.1.into_remainder());
    if !co.is_empty() {
        let block = chroma_block(bgra.0.remainder(), bgra.1.remainder());
        write(co, &block[0]);
        write(cg, &block[1]);
    }
}

/// `Co = (sum of the Co of 4 pixels + 1024) >> 3`, and the same for Cg.
#[inline]
fn chroma_block(top: &[u8], bottom: &[u8]) -> [[u8; LANES]; 2] {
    let (top, bottom) = (load_ycocg(top), load_ycocg(bottom));
    let average = |plane: usize| {
        let sums: i32x8 = cast([0, 1].map(|half| add_pairs(top[half][plane] + bottom[half][plane])));
        let averages: i32x8 = (sums + i32x8::splat(1024)) >> 3;
        i16x8::from_i32x8_saturate(averages)
    };
    cast(u8x16::narrow_i16x8(average(1), average(2)))
}

#[inline]
fn add_pairs(values: i16x8) -> i32x4 {
    values.dot(i16x8::splat(1))
}

/// Loads 16 pixels as two groups of Y, Co and Cg.
#[inline]
fn load_ycocg(bgra: &[u8]) -> [[i16x8; 3]; 2] {
    let halves: [[u8; BYTES / 2]; 2] = cast(pad::<_, BYTES>(bgra));
    halves.map(|half| from_bgr(load_bgr(half)))
}

fn bgra_row(luma: &[u8], co: &[u8], cg: &[u8], bgra: &mut [u8]) {
    let mut luma = luma.chunks_exact(PIXELS);
    let mut chroma = (co.chunks_exact(LANES), cg.chunks_exact(LANES));
    let mut bgra = bgra.chunks_exact_mut(BYTES);
    let planes = luma.by_ref().zip(chroma.0.by_ref().zip(chroma.1.by_ref()));
    for ((luma, (co, cg)), bgra) in planes.zip(bgra.by_ref()) {
        write(bgra, &bgra_block(luma, co, cg));
    }

    let bgra = bgra.into_remainder();
    if !bgra.is_empty() {
        write(
            bgra,
            &bgra_block(luma.remainder(), chroma.0.remainder(), chroma.1.remainder()),
        );
    }
}

/// The formulas are the ones of YCoCg-R, where Co and Cg are first replaced by `2 Co - 255` and
/// `2 Cg - 255`. The shifts then disappear:
///
/// ```text
/// G = Y + Cg - 127
/// B = Y - Cg - Co + 256
/// R = Y - Cg + Co + 1
/// ```
#[inline]
fn bgra_block(luma: &[u8], co: &[u8], cg: &[u8]) -> [u8; BYTES] {
    let luma: i16x8 = cast(pad::<_, PIXELS>(luma));
    let [co, cg] = [co, cg].map(|plane| i16x8::from_u8x16_low(cast([pad(plane), [0; LANES]])));

    // Even and odd pixels, so that each lane matches one sample of Co and Cg.
    let low_bytes = i16x8::splat(0xFF);
    let shifted: i16x8 = luma >> 8;
    let (even, odd) = (luma & low_bytes, shifted & low_bytes);

    let color = |offset: i16x8| {
        let (even, odd) = (even + offset, odd + offset);
        u8x16::unpack_low(u8x16::narrow_i16x8(even, even), u8x16::narrow_i16x8(odd, odd))
    };
    let bgr = [
        color(i16x8::splat(256) - cg - co),
        color(cg - i16x8::splat(127)),
        color(co - cg + i16x8::splat(1)),
    ];
    store_bgr(bgr, OPAQUE)
}
