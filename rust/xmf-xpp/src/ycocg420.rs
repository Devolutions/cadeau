// This replaces C code that was a port of the SSE2 color conversions of libjpeg-turbo, and is partly derived from it. It has
// been altered. The notice of the original:
//
// Copyright (C) 1999-2006, MIYASAKA Masaru.
//
// This software is provided 'as-is', without any express or implied
// warranty.  In no event will the authors be held liable for any damages
// arising from the use of this software.
//
// Permission is granted to anyone to use this software for any purpose,
// including commercial applications, and to alter it and redistribute it
// freely, subject to the following restrictions:
//
// 1. The origin of this software must not be misrepresented; you must not
//    claim that you wrote the original software. If you use this software
//    in a product, an acknowledgment in the product documentation would be
//    appreciated but is not required.
// 2. Altered source versions must be plainly marked as such, and must not be
//    misrepresented as being the original software.
// 3. This notice may not be removed or altered from any source distribution.

use bytemuck::cast;
use wide::{i16x8, i32x4, i32x8, u8x16};

use crate::error::{PlaneError, PlaneName};
use crate::pixels::{last_block, load_bgr, pad, store_bgr, write, LANES, OPAQUE};
use crate::plane::{pixel_row_len, row_start, Plane, PlaneMut, BYTES_PER_PIXEL};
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
        convert_luma(src.row(y, row_len), luma.row_mut(y, width));
    }
    if blocks == 0 {
        return Ok(());
    }
    for y in 0..block_rows {
        // Drops the last column of an odd width.
        let [top, bottom] = [2 * y, 2 * y + 1].map(|y| &src.row(y, row_len)[..blocks * 2 * BYTES_PER_PIXEL]);
        convert_chroma(top, bottom, co.row_mut(y, blocks), cg.row_mut(y, blocks));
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
        convert_to_bgra(luma.row(y, width), co, cg, dst.row_mut(y, row_len));
    }
    Ok(())
}

/// Converts one row of BGRA to Y. The length of `luma` is the width.
///
/// # Errors
///
/// Fails without writing anything when `bgra` is too short.
pub fn bgra_to_luma(bgra: &[u8], luma: &mut [u8]) -> Result<(), PlaneError> {
    let bgra = row_start(PlaneName::Source, bgra, pixel_row_len(luma.len()))?;
    convert_luma(bgra, luma);
    Ok(())
}

/// Converts two rows of BGRA to a row of Co and a row of Cg. The length of `co` is half the width, rounded down.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
pub fn bgra_to_chroma(top: &[u8], bottom: &[u8], co: &mut [u8], cg: &mut [u8]) -> Result<(), PlaneError> {
    let blocks = co.len();
    let row_len = pixel_row_len(blocks.saturating_mul(2));
    let top = row_start(PlaneName::Source, top, row_len)?;
    let bottom = row_start(PlaneName::Source, bottom, row_len)?;
    row_start(PlaneName::Cg, cg, blocks)?;
    convert_chroma(top, bottom, co, &mut cg[..blocks]);
    Ok(())
}

/// Converts one row of Y, with its row of Co and Cg, to BGRA. The length of `co` is half the width.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
pub fn ycocg420_to_bgra_row(luma: &[u8], co: &[u8], cg: &[u8], bgra: &mut [u8]) -> Result<(), PlaneError> {
    let width = co.len().saturating_mul(2);
    let row_len = pixel_row_len(width);
    let luma = row_start(PlaneName::Y, luma, width)?;
    let cg = row_start(PlaneName::Cg, cg, co.len())?;
    row_start(PlaneName::Destination, bgra, row_len)?;
    convert_to_bgra(luma, co, cg, &mut bgra[..row_len]);
    Ok(())
}

fn convert_luma(bgra: &[u8], luma: &mut [u8]) {
    for (bgra, luma) in bgra.chunks_exact(BYTES).zip(luma.chunks_exact_mut(PIXELS)) {
        write(luma, &luma_block(bgra));
    }
    if let Some(start) = last_block::<PIXELS>(luma.len()) {
        write(&mut luma[start..], &luma_block(&bgra[start * BYTES_PER_PIXEL..]));
    }
}

#[allow(clippy::inline_always)] // Otherwise it is only inlined if it is called once.
#[inline(always)]
fn luma_block(bgra: &[u8]) -> [u8; PIXELS] {
    let [low, high] = load_ycocg(bgra).map(|[luma, _, _]| luma);
    u8x16::narrow_i16x8(low, high).to_array()
}

fn convert_chroma(top: &[u8], bottom: &[u8], co: &mut [u8], cg: &mut [u8]) {
    let bgra = top.chunks_exact(BYTES).zip(bottom.chunks_exact(BYTES));
    let planes = co.chunks_exact_mut(LANES).zip(cg.chunks_exact_mut(LANES));
    for ((top, bottom), (co, cg)) in bgra.zip(planes) {
        let block = chroma_block(top, bottom);
        write(co, &block[0]);
        write(cg, &block[1]);
    }
    if let Some(start) = last_block::<LANES>(co.len()) {
        let first = start * 2 * BYTES_PER_PIXEL;
        let block = chroma_block(&top[first..], &bottom[first..]);
        write(&mut co[start..], &block[0]);
        write(&mut cg[start..], &block[1]);
    }
}

/// `Co = (sum of the Co of 4 pixels + 1024) >> 3`, and the same for Cg.
#[allow(clippy::inline_always)] // Otherwise it is only inlined if it is called once.
#[inline(always)]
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

fn convert_to_bgra(luma: &[u8], co: &[u8], cg: &[u8], bgra: &mut [u8]) {
    let chroma = co.chunks_exact(LANES).zip(cg.chunks_exact(LANES));
    let planes = luma.chunks_exact(PIXELS).zip(chroma);
    for ((luma, (co, cg)), bgra) in planes.zip(bgra.chunks_exact_mut(BYTES)) {
        write(bgra, &bgra_block(luma, co, cg));
    }
    if let Some(start) = last_block::<LANES>(co.len()) {
        let block = bgra_block(&luma[2 * start..], &co[start..], &cg[start..]);
        write(&mut bgra[start * 2 * BYTES_PER_PIXEL..], &block);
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
#[allow(clippy::inline_always)] // Otherwise it is only inlined if it is called once.
#[inline(always)]
fn bgra_block(luma: &[u8], co: &[u8], cg: &[u8]) -> [u8; BYTES] {
    let luma: i16x8 = cast(pad::<_, PIXELS>(luma));
    // `i16x8::from_u8x16_low` does the same, but `wide` 0.7 has no vector version of it for WebAssembly.
    let [co, cg]: [i16x8; 2] =
        [co, cg].map(|plane| cast(u8x16::unpack_low(cast([pad(plane), [0; LANES]]), u8x16::ZERO)));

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
