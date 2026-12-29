//! Loads and stores blocks of pixels as vectors, and loops over rows.
//!
//! What is left at the end of a row is converted with the last pixels before it, which are thus converted twice. If the
//! row is shorter than a block, it is filled up with zeros by [`pad`], and cut again by [`write()`].

use bytemuck::{cast, cast_slice, cast_slice_mut, Pod};
use wide::{i16x8, i8x16, u8x16};

use crate::error::{PlaneError, PlaneName};
use crate::plane::{pixel_row_len, row_start, Plane, PlaneMut, BYTES_PER_PIXEL};
use crate::Size;

/// Pixels in a vector of 16-bit values.
pub(crate) const LANES: usize = 8;

/// Below this width, pixels are converted one by one with `convert_pixel`. Filling up a block takes longer.
const FEW_PIXELS: usize = LANES;

/// Selects the low byte of each 16-bit lane.
const LOW_BYTES: i16x8 = i16x8::new([0xFF; 8]);

/// Bits to flip in a pixel whose alpha is 0, to make it opaque.
pub(crate) const OPAQUE: Pixel = [0, 0, 0, 0xFF];

/// The same, and adds 128 to colors that are signed bytes.
const OPAQUE_FROM_SIGNED: Pixel = [0x80, 0x80, 0x80, 0xFF];

type Pixel = [u8; BYTES_PER_PIXEL];

/// Copies values to an array, and fills it up with zeros.
#[inline]
pub(crate) fn pad<T: Pod, const N: usize>(values: &[T]) -> [T; N] {
    // The usual case, which the compiler turns into vector loads.
    if let Ok(block) = values.try_into() {
        return block;
    }
    let mut block = [T::zeroed(); N];
    copy_start(cast_slice(values), cast_slice_mut(&mut block));
    block
}

/// Copies the start of a block to a slice.
#[inline]
pub(crate) fn write<T: Pod, const N: usize>(values: &mut [T], block: &[T; N]) {
    // The usual case, which the compiler turns into vector stores.
    if let Ok(values) = <&mut [T; N]>::try_from(&mut *values) {
        *values = *block;
        return;
    }
    copy_start(cast_slice(block), cast_slice_mut(values));
}

/// Copies as many bytes as the shorter slice has.
///
/// The lengths of the parts are constants, because calling `memcpy` takes longer than converting a small image.
#[inline]
fn copy_start(from: &[u8], to: &mut [u8]) {
    #[inline]
    fn copy_part<const N: usize>(from: &[u8], to: &mut [u8], start: &mut usize) {
        while let (Some(from), Some(to)) = (from.get(*start..*start + N), to.get_mut(*start..*start + N)) {
            to.copy_from_slice(from);
            *start += N;
        }
    }

    let mut start = 0;
    copy_part::<16>(from, to, &mut start);
    copy_part::<4>(from, to, &mut start);
    copy_part::<1>(from, to, &mut start);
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
    convert_pixel: impl Fn([i16; 3]) -> [i16; 3],
) -> Result<(), PlaneError> {
    let (width, row_len) = (size.width, pixel_row_len(size.width));
    src.check(PlaneName::Source, row_len, size.height)?;
    for (plane, name) in dst.iter().zip(names) {
        plane.check(name, width, size.height)?;
    }
    if width == 0 {
        return Ok(());
    }

    let [first, second, third] = dst;
    for y in 0..size.height {
        let planes = [
            first.row_mut(y, width),
            second.row_mut(y, width),
            third.row_mut(y, width),
        ];
        split_row(src.row(y, row_len), planes, &convert, &convert_pixel);
    }
    Ok(())
}

/// Converts a row of BGRA to three planes, whose length is the number of pixels.
#[inline]
pub(crate) fn split_row(
    bgra: &[u8],
    [first, second, third]: [&mut [i16]; 3],
    convert: impl Fn([i16x8; 3]) -> [i16x8; 3],
    convert_pixel: impl Fn([i16; 3]) -> [i16; 3],
) {
    if first.len() < FEW_PIXELS {
        // First, because preparing the other loop takes a noticeable time for such a row.
        for (x, bgra) in bgra.chunks_exact(BYTES_PER_PIXEL).enumerate().take(first.len()) {
            [first[x], second[x], third[x]] = convert_pixel([bgra[0], bgra[1], bgra[2]].map(i16::from));
        }
        return;
    }
    let planes = first
        .chunks_exact_mut(LANES)
        .zip(second.chunks_exact_mut(LANES))
        .zip(third.chunks_exact_mut(LANES));
    for (bgra, ((first, second), third)) in bgra.chunks_exact(LANES * BYTES_PER_PIXEL).zip(planes) {
        split_block(bgra, [first, second, third], &convert);
    }
    if let Some(start) = last_block::<LANES>(first.len()) {
        split_block(
            &bgra[start * BYTES_PER_PIXEL..],
            [&mut first[start..], &mut second[start..], &mut third[start..]],
            &convert,
        );
    }
}

/// Converts a block of up to [`LANES`] pixels.
#[allow(clippy::inline_always)] // Otherwise it is only inlined if it is called once.
#[inline(always)]
fn split_block(bgra: &[u8], planes: [&mut [i16]; 3], convert: impl Fn([i16x8; 3]) -> [i16x8; 3]) {
    let values = convert(load_bgr(pad(bgra)));
    for (plane, values) in planes.into_iter().zip(&values) {
        write(plane, values.as_array_ref());
    }
}

/// Returns where the last block of a row starts, if the row does not end with a whole block.
#[inline]
pub(crate) fn last_block<const N: usize>(width: usize) -> Option<usize> {
    (width % N != 0).then(|| width.saturating_sub(N))
}

/// Same as [`split_row`], after checking the lengths.
pub(crate) fn split_checked_row(
    bgra: &[u8],
    planes: [&mut [i16]; 3],
    names: [PlaneName; 3],
    convert: impl Fn([i16x8; 3]) -> [i16x8; 3],
    convert_pixel: impl Fn([i16; 3]) -> [i16; 3],
) -> Result<(), PlaneError> {
    let [first, second, third] = planes;
    let width = first.len();
    let bgra = row_start(PlaneName::Source, bgra, pixel_row_len(width))?;
    row_start(names[1], second, width)?;
    row_start(names[2], third, width)?;
    split_row(
        bgra,
        [first, &mut second[..width], &mut third[..width]],
        convert,
        convert_pixel,
    );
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
    convert_pixel: impl Fn([i32; 3]) -> [i32; 3],
) -> Result<(), PlaneError> {
    let (width, row_len) = (size.width, pixel_row_len(size.width));
    for (plane, name) in src.iter().zip(names) {
        plane.check(name, width, size.height)?;
    }
    dst.check(PlaneName::Destination, row_len, size.height)?;
    if width == 0 {
        return Ok(());
    }

    for y in 0..size.height {
        join_row(
            src.map(|plane| plane.row(y, width)),
            dst.row_mut(y, row_len),
            &convert,
            &convert_pixel,
        );
    }
    Ok(())
}

/// Converts a row of three planes, whose length is the number of pixels, to BGRA. See [`join_planes`].
#[inline]
pub(crate) fn join_row(
    [first, second, third]: [&[i16]; 3],
    bgra: &mut [u8],
    convert: impl Fn([i16x8; 3]) -> [i16x8; 3],
    convert_pixel: impl Fn([i32; 3]) -> [i32; 3],
) {
    const PIXELS: usize = 2 * LANES;

    if first.len() < FEW_PIXELS {
        let planes = first.iter().zip(second).zip(third);
        for (((first, second), third), bgra) in planes.zip(bgra.chunks_exact_mut(BYTES_PER_PIXEL)) {
            let values = convert_pixel([*first, *second, *third].map(i32::from));
            let [b, g, r] = values.map(|value| value.clamp(-128, 127).to_le_bytes()[0]);
            let pixel = u32::from_ne_bytes([b, g, r, 0]) ^ u32::from_ne_bytes(OPAQUE_FROM_SIGNED);
            bgra.copy_from_slice(&pixel.to_ne_bytes());
        }
        return;
    }
    let planes = first
        .chunks_exact(PIXELS)
        .zip(second.chunks_exact(PIXELS))
        .zip(third.chunks_exact(PIXELS));
    for (((first, second), third), bgra) in planes.zip(bgra.chunks_exact_mut(PIXELS * BYTES_PER_PIXEL)) {
        write(bgra, &join_block([first, second, third], &convert));
    }
    if let Some(start) = last_block::<PIXELS>(first.len()) {
        let block = join_block([&first[start..], &second[start..], &third[start..]], &convert);
        write(&mut bgra[start * BYTES_PER_PIXEL..], &block);
    }
}

/// Converts a block of up to `2 * LANES` pixels.
#[allow(clippy::inline_always)] // See `split_block`.
#[inline(always)]
fn join_block(
    [first, second, third]: [&[i16]; 3],
    convert: impl Fn([i16x8; 3]) -> [i16x8; 3],
) -> [u8; 2 * LANES * BYTES_PER_PIXEL] {
    let load = |values: &[i16]| -> [i16x8; 2] { cast(pad::<_, { 2 * LANES }>(values)) };
    let (first, second, third) = (load(first), load(second), load(third)); // `map` calls a function here, which is slow.
    let low = convert([first[0], second[0], third[0]]);
    let high = convert([first[1], second[1], third[1]]);
    let narrow = |channel: usize| -> u8x16 { cast(i8x16::from_i16x16_saturate(cast([low[channel], high[channel]]))) };
    store_bgr([narrow(0), narrow(1), narrow(2)], OPAQUE_FROM_SIGNED)
}

/// Same as [`join_row`], after checking the lengths.
pub(crate) fn join_checked_row(
    [first, second, third]: [&[i16]; 3],
    names: [PlaneName; 3],
    bgra: &mut [u8],
    convert: impl Fn([i16x8; 3]) -> [i16x8; 3],
    convert_pixel: impl Fn([i32; 3]) -> [i32; 3],
) -> Result<(), PlaneError> {
    let (width, row_len) = (first.len(), pixel_row_len(first.len()));
    let second = row_start(names[1], second, width)?;
    let third = row_start(names[2], third, width)?;
    row_start(PlaneName::Destination, bgra, row_len)?;
    join_row([first, second, third], &mut bgra[..row_len], convert, convert_pixel);
    Ok(())
}
