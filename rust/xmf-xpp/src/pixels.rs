//! Loads and stores blocks of pixels as vectors, and loops over rows.
//!
//! The last block of a row can be shorter. It is filled up with zeros by [`pad`], goes through the
//! same code as the others, and is cut again by [`write()`]. The loops handle it apart from the whole
//! blocks, whose constant length is what lets the compiler keep them in registers.

use bytemuck::cast;
use wide::{i16x8, i8x16, u8x16};

use crate::error::{PlaneError, PlaneName};
use crate::plane::{pixel_row_len, Plane, PlaneMut, BYTES_PER_PIXEL};
use crate::Size;

/// Pixels in a vector of 16-bit values.
pub(crate) const LANES: usize = 8;

/// Selects the low byte of each 16-bit lane.
const LOW_BYTES: i16x8 = i16x8::new([0xFF; 8]);

/// Bits to flip in a pixel whose alpha is 0, to make it opaque.
pub(crate) const OPAQUE: Pixel = [0, 0, 0, 0xFF];

/// The same, and adds 128 to colors that are signed bytes.
const OPAQUE_FROM_SIGNED: Pixel = [0x80, 0x80, 0x80, 0xFF];

type Pixel = [u8; BYTES_PER_PIXEL];

/// Copies values to an array, and fills it up with zeros.
#[inline]
pub(crate) fn pad<T: Copy + Default, const N: usize>(values: &[T]) -> [T; N] {
    // The usual case, which the compiler turns into vector loads.
    if let Ok(block) = values.try_into() {
        return block;
    }
    let mut block = [T::default(); N];
    for (block, value) in block.iter_mut().zip(values) {
        *block = *value;
    }
    block
}

/// Copies the start of a block to a slice.
#[inline]
pub(crate) fn write<T: Copy, const N: usize>(values: &mut [T], block: &[T; N]) {
    // The usual case, which the compiler turns into vector stores.
    if let Ok(values) = <&mut [T; N]>::try_from(&mut *values) {
        *values = *block;
        return;
    }
    for (value, block) in values.iter_mut().zip(block) {
        *value = *block;
    }
}

/// Loads 8 BGRA pixels as B, G and R.
#[inline]
pub(crate) fn load_bgr(bgra: [u8; LANES * BYTES_PER_PIXEL]) -> [i16x8; 3] {
    let [first, second]: [i16x8; 2] = cast(bgra);
    let b_and_r: i16x8 = cast(u8x16::narrow_i16x8(first & LOW_BYTES, second & LOW_BYTES));
    let g_and_a: i16x8 = cast(u8x16::narrow_i16x8(high_bytes(first), high_bytes(second)));
    [b_and_r & LOW_BYTES, g_and_a & LOW_BYTES, high_bytes(b_and_r)]
}

/// Interleaves 16 pixels of B, G and R, with an alpha of 0, then flips some bits in each pixel.
#[inline]
pub(crate) fn store_bgr([b, g, r]: [u8x16; 3], flip: Pixel) -> [u8; 2 * LANES * BYTES_PER_PIXEL] {
    let zero = u8x16::new([0; 16]);
    let (br_low, br_high) = (u8x16::unpack_low(b, r), u8x16::unpack_high(b, r));
    let (g_low, g_high) = (u8x16::unpack_low(g, zero), u8x16::unpack_high(g, zero));
    // The alpha is set last, because the compiler makes slow code from an unpack with 255.
    let pixels = [
        u8x16::unpack_low(br_low, g_low),
        u8x16::unpack_high(br_low, g_low),
        u8x16::unpack_low(br_high, g_high),
        u8x16::unpack_high(br_high, g_high),
    ];
    let flip: u8x16 = cast([flip; 4]);
    cast(pixels.map(|pixels| pixels ^ flip))
}

#[inline]
fn high_bytes(values: i16x8) -> i16x8 {
    let shifted: i16x8 = values >> 8;
    shifted & LOW_BYTES
}

/// Converts BGRA to three planes of the same size. `convert` gets B, G and R.
pub(crate) fn split_planes(
    src: Plane<'_, u8>,
    dst: &mut [PlaneMut<'_, i16>; 3],
    names: [PlaneName; 3],
    size: Size,
    convert: impl Fn([i16x8; 3]) -> [i16x8; 3],
) -> Result<(), PlaneError> {
    const BLOCK: usize = LANES * BYTES_PER_PIXEL;

    let (width, row_len) = (size.width, pixel_row_len(size.width));
    src.check(PlaneName::Source, row_len, size.height)?;
    for (plane, name) in dst.iter().zip(names) {
        plane.check(name, width, size.height)?;
    }
    if width == 0 {
        return Ok(());
    }

    let whole = width - width % LANES;
    let convert_block = |bgra: &[u8], planes: [&mut [i16]; 3]| {
        let values = convert(load_bgr(pad(bgra)));
        for (plane, values) in planes.into_iter().zip(&values) {
            write(plane, values.as_array_ref());
        }
    };

    let [first, second, third] = dst;
    for y in 0..size.height {
        let (bgra, bgra_rest) = src.row(y, row_len).split_at(whole * BYTES_PER_PIXEL);
        let (first, first_rest) = first.row_mut(y, width).split_at_mut(whole);
        let (second, second_rest) = second.row_mut(y, width).split_at_mut(whole);
        let (third, third_rest) = third.row_mut(y, width).split_at_mut(whole);

        let planes = first
            .chunks_exact_mut(LANES)
            .zip(second.chunks_exact_mut(LANES))
            .zip(third.chunks_exact_mut(LANES));
        for (bgra, ((first, second), third)) in bgra.chunks_exact(BLOCK).zip(planes) {
            convert_block(bgra, [first, second, third]);
        }
        if !bgra_rest.is_empty() {
            convert_block(bgra_rest, [first_rest, second_rest, third_rest]);
        }
    }
    Ok(())
}

/// Converts three planes of the same size to BGRA.
///
/// `convert` returns B, G and R minus 128, which are then clamped to a byte. This offset is the one
/// of the luma planes, so it never has to be added to 16-bit values.
pub(crate) fn join_planes(
    src: [Plane<'_, i16>; 3],
    names: [PlaneName; 3],
    dst: &mut PlaneMut<'_, u8>,
    size: Size,
    convert: impl Fn([i16x8; 3]) -> [i16x8; 3],
) -> Result<(), PlaneError> {
    const PIXELS: usize = 2 * LANES;

    let (width, row_len) = (size.width, pixel_row_len(size.width));
    for (plane, name) in src.iter().zip(names) {
        plane.check(name, width, size.height)?;
    }
    dst.check(PlaneName::Destination, row_len, size.height)?;
    if width == 0 {
        return Ok(());
    }

    let convert_block = |values: [&[i16]; 3]| {
        let [first, second, third]: [[i16x8; 2]; 3] = values.map(|values| cast(pad::<_, PIXELS>(values)));
        let low = convert([first[0], second[0], third[0]]);
        let high = convert([first[1], second[1], third[1]]);
        let narrow =
            |channel: usize| -> u8x16 { cast(i8x16::from_i16x16_saturate(cast([low[channel], high[channel]]))) };
        store_bgr([narrow(0), narrow(1), narrow(2)], OPAQUE_FROM_SIGNED)
    };

    let whole = width - width % PIXELS;
    for y in 0..size.height {
        let rows = src.map(|plane| plane.row(y, width).split_at(whole));
        let [(first, first_rest), (second, second_rest), (third, third_rest)] = rows;
        let (bgra, bgra_rest) = dst.row_mut(y, row_len).split_at_mut(whole * BYTES_PER_PIXEL);

        let planes = first
            .chunks_exact(PIXELS)
            .zip(second.chunks_exact(PIXELS))
            .zip(third.chunks_exact(PIXELS));
        for (((first, second), third), bgra) in planes.zip(bgra.chunks_exact_mut(PIXELS * BYTES_PER_PIXEL)) {
            write(bgra, &convert_block([first, second, third]));
        }
        if !bgra_rest.is_empty() {
            write(bgra_rest, &convert_block([first_rest, second_rest, third_rest]));
        }
    }
    Ok(())
}
