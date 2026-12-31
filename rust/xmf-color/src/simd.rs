//! Fast versions of the row functions in [`scalar`], with the same results.
//!
//! They use 128-bit vectors from the `wide` crate, which are SSE2 on x86-64 and NEON on arm64. Some
//! versions of the compiler can vectorise plain code for YCbCr to BGRA, but others cannot: it is then
//! several times slower. What is left at the end of a row goes through the scalar version.

use bytemuck::cast;
use wide::{i16x8, i32x4, i32x8, u16x8, u64x2, u8x16};

use crate::convert::Kernels;
use crate::plane::BYTES_PER_PIXEL;
use crate::scalar;

/// Row functions that work on many pixels at once.
pub(crate) struct Simd;

impl Kernels for Simd {
    #[inline]
    fn luma_row(bgra: &[u8], y: &mut [u8]) {
        luma_row(bgra, y);
    }

    #[inline]
    fn chroma_row(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]) {
        chroma_row(top, bottom, u, v);
    }

    #[inline]
    fn bgra_row(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
        bgra_row(y, u, v, bgra);
    }
}

/// Pixels converted at once.
pub(crate) const PIXELS: usize = 16;

/// Size of these pixels in bytes.
pub(crate) const BYTES: usize = PIXELS * BYTES_PER_PIXEL;

/// Selects the low byte of each 16-bit lane.
pub(crate) const LOW_BYTES: i16x8 = i16x8::new([0xFF; 8]);

/// Selects the low half of each 64-bit lane.
const LOW_HALVES: u64x2 = u64x2::new([0xFFFF_FFFF; 2]);

#[inline]
fn luma_row(bgra: &[u8], y: &mut [u8]) {
    let mut bgra = bgra.chunks_exact(BYTES);
    let mut y = y.chunks_exact_mut(PIXELS);

    for (bgra, y) in bgra.by_ref().zip(y.by_ref()) {
        let [low, high] = load_channels(bgra).map(luma);
        y.copy_from_slice(&u8x16::narrow_i16x8(low, high).to_array());
    }

    let mut bgra = bgra.remainder().chunks_exact(BYTES / 4);
    let mut y = y.into_remainder().chunks_exact_mut(PIXELS / 4);

    for (bgra, y) in bgra.by_ref().zip(y.by_ref()) {
        let (br, ga) = split_channels(load_vector(bgra));
        let [luma, ..]: [[u8; PIXELS / 4]; 4] = cast(narrow([weigh(br, ga, [18, 54], 183) >> 8; 4]));
        y.copy_from_slice(&luma);
    }

    scalar::luma_row(bgra.remainder(), y.into_remainder());
}

#[inline]
fn chroma_row(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]) {
    if bottom.is_empty() {
        return scalar::chroma_row(top, bottom, u, v);
    }

    // Split by pixels: U and V are rounded up, so they can have one more whole chunk than BGRA.
    let vectors = top.len() / BYTES;
    let (top, top_rest) = top.split_at(vectors * BYTES);
    let (bottom, bottom_rest) = bottom.split_at(vectors * BYTES);
    let (u, u_rest) = u.split_at_mut(vectors * PIXELS / 2);
    let (v, v_rest) = v.split_at_mut(vectors * PIXELS / 2);

    let rows = top.chunks_exact(BYTES).zip(bottom.chunks_exact(BYTES));
    let chroma_rows = u.chunks_exact_mut(PIXELS / 2).zip(v.chunks_exact_mut(PIXELS / 2));

    for ((top, bottom), (u, v)) in rows.zip(chroma_rows) {
        let (top, bottom) = (load_channels(top), load_channels(bottom));
        // The average of each block, for B, G and R.
        let [b, g, r] = [0, 1, 2].map(|channel| {
            let [low, high] = [0, 1].map(|half| {
                let sums: i32x4 = (top[half][channel] + bottom[half][channel]).dot(i16x8::splat(1));
                sums >> 2
            });
            i16x8::from_i32x8_saturate(cast([low, high]))
        });
        let [new_u, new_v] = chroma([b, g, r]);
        let planes: [[u8; PIXELS / 2]; 2] = cast(u8x16::narrow_i16x8(new_u, new_v));
        u.copy_from_slice(&planes[0]);
        v.copy_from_slice(&planes[1]);
    }

    // Then 4 pixels at once.
    let blocks = top_rest.len() / (BYTES / 4) * 2;
    let (top, top_rest) = top_rest.split_at(blocks * 2 * BYTES_PER_PIXEL);
    let (bottom, bottom_rest) = bottom_rest.split_at(blocks * 2 * BYTES_PER_PIXEL);
    let (u, u_rest) = u_rest.split_at_mut(blocks);
    let (v, v_rest) = v_rest.split_at_mut(blocks);

    let rows = top.chunks_exact(BYTES / 4).zip(bottom.chunks_exact(BYTES / 4));
    for ((top, bottom), (u, v)) in rows.zip(u.chunks_exact_mut(2).zip(v.chunks_exact_mut(2))) {
        let chroma = chroma_of_blocks(load_vector(top), load_vector(bottom));
        let [u0, v0, u1, v1, ..] = narrow([chroma; 4]).to_array();
        u.copy_from_slice(&[u0, u1]);
        v.copy_from_slice(&[v0, v1]);
    }

    scalar::chroma_row(top_rest, bottom_rest, u_rest, v_rest);
}

/// Loads 16 pixels, as B, G and R of the first 8 ones and then of the others.
#[inline]
fn load_channels(bgra: &[u8]) -> [[i16x8; 3]; 2] {
    let [first, second, third, fourth] = load(bgra).map(split_channels);
    [[first, second], [third, fourth]].map(|[(br0, ga0), (br1, ga1)]| {
        let br: i16x8 = cast(u8x16::narrow_i16x8(br0, br1));
        let ga: i16x8 = cast(u8x16::narrow_i16x8(ga0, ga1));
        let r: i16x8 = br >> 8;
        [br & LOW_BYTES, ga & LOW_BYTES, r & LOW_BYTES]
    })
}

/// Same formula as the scalar version. The sum fits in 16 bits without a sign.
#[inline]
fn luma([b, g, r]: [i16x8; 3]) -> i16x8 {
    let sum: u16x8 = cast(weigh_channels([b, g, r], [18, 183, 54]));
    cast(sum >> 8)
}

/// U and V, with the same formulas as the scalar version. The sums fit in 16 bits with a sign.
#[inline]
fn chroma(bgr: [i16x8; 3]) -> [i16x8; 2] {
    [[128, -99, -29], [-12, -116, 128]].map(|weights| {
        let difference: i16x8 = weigh_channels(bgr, weights) >> 8;
        difference + i16x8::splat(128)
    })
}

#[inline]
fn weigh_channels([b, g, r]: [i16x8; 3], [b_weight, g_weight, r_weight]: [i16; 3]) -> i16x8 {
    b * i16x8::splat(b_weight) + g * i16x8::splat(g_weight) + r * i16x8::splat(r_weight)
}

/// Y, U and V of 16 pixels.
#[derive(Clone, Copy)]
pub(crate) struct YuvBlock {
    pub(crate) y: u8x16,
    pub(crate) u: u8x16,
    pub(crate) v: u8x16,
}

impl YuvBlock {
    #[inline]
    pub(crate) fn new(bgra: &[u8]) -> Self {
        let [low, high] = load_channels(bgra).map(|bgr| {
            let [u, v] = chroma(bgr);
            [luma(bgr), u, v]
        });
        Self {
            y: u8x16::narrow_i16x8(low[0], high[0]),
            u: u8x16::narrow_i16x8(low[1], high[1]),
            v: u8x16::narrow_i16x8(low[2], high[2]),
        }
    }
}

/// Computes U and V for two blocks of 2x2 pixels, in the order U0, V0, U1, V1.
#[inline]
fn chroma_of_blocks(top: i16x8, bottom: i16x8) -> i32x4 {
    let (top_br, top_ga) = split_channels(top);
    let (bottom_br, bottom_ga) = split_channels(bottom);
    chroma_pairs(average(top_br + bottom_br), average(top_ga + bottom_ga))
}

/// Loads 4 pixels.
#[inline]
fn load_vector(bgra: &[u8]) -> i16x8 {
    let mut bytes = [0; BYTES / 4];
    bytes.copy_from_slice(bgra);
    cast(bytes)
}

/// Loads 16 pixels, 4 per vector.
#[inline]
pub(crate) fn load(bgra: &[u8]) -> [i16x8; 4] {
    let mut bytes = [0; BYTES];
    bytes.copy_from_slice(bgra);
    cast(bytes)
}

/// Splits 4 pixels into 16-bit lanes of alternating B and R, and of alternating G and A.
#[inline]
pub(crate) fn split_channels(pixels: i16x8) -> (i16x8, i16x8) {
    let high_bytes: i16x8 = pixels >> 8;
    (pixels & LOW_BYTES, high_bytes & LOW_BYTES)
}

/// Computes a weighted sum of B, R and G for each pixel. A is ignored.
#[inline]
pub(crate) fn weigh(br: i16x8, ga: i16x8, [b, r]: [i16; 2], g: i16) -> i32x4 {
    br.dot(i16x8::new([b, r, b, r, b, r, b, r])) + ga.dot(i16x8::new([g, 0, g, 0, g, 0, g, 0]))
}

/// Adds the two pixels in each 64-bit lane and divides by 4. The high half of the lane becomes 0.
///
/// The lanes are sums of 2 bytes, so nothing carries from one to the next.
#[inline]
fn average(sums: i16x8) -> i16x8 {
    let sums: u64x2 = cast(sums);
    let sums: i16x8 = cast((sums + (sums >> 32)) & LOW_HALVES);
    sums >> 2
}

/// Computes U and V for two blocks, in the order U0, V0, U1, V1.
#[inline]
fn chroma_pairs(br: i16x8, ga: i16x8) -> i32x4 {
    // 128, scaled like the weights. Adding it before the shift is the same as adding 128 after.
    let offset = i32x4::splat(128 << 8);
    let u: u64x2 = cast((weigh(br, ga, [128, -29], -99) + offset) >> 8);
    let v: u64x2 = cast((weigh(br, ga, [-12, 128], -116) + offset) >> 8);
    cast((u & LOW_HALVES) | (v << 32))
}

/// Narrows 16 values to bytes. They are all between 0 and 255 already.
#[inline]
pub(crate) fn narrow(values: [i32x4; 4]) -> u8x16 {
    let [low, high]: [i32x8; 2] = cast(values);
    u8x16::narrow_i16x8(i16x8::from_i32x8_saturate(low), i16x8::from_i32x8_saturate(high))
}

/// Same formulas as the scalar version, rearranged to fit in 16 bits.
///
/// Whole multiples of 256 can be taken out of the shift: `(256 Y + 403 V) >> 8` is equal to
/// `Y + V + ((147 V) >> 8)`, and `(256 Y + 475 U) >> 8` to `Y + U + ((219 U) >> 8)`.
#[inline]
fn bgra_row(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
    if y.len() < 4 {
        bgra_short_row(y, u, v, bgra);
    } else {
        bgra_long_row(y, u, v, bgra);
    }
}

/// Converts at least 4 pixels. This is not inlined, because the shortest rows would then take longer.
#[inline(never)]
fn bgra_long_row(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
    match y.len() {
        0..=7 => bgra_blocks::<4>(y, u, v, bgra),
        8..=15 => bgra_blocks::<8>(y, u, v, bgra),
        _ => bgra_blocks::<PIXELS>(y, u, v, bgra),
    }
}

/// Converts a row of at least `N` pixels.
#[inline]
fn bgra_blocks<const N: usize>(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
    let chroma = u.chunks_exact(N / 2).zip(v.chunks_exact(N / 2));
    let planes = y.chunks_exact(N).zip(chroma);
    for ((y, (u, v)), bgra) in planes.zip(bgra.chunks_exact_mut(N * BYTES_PER_PIXEL)) {
        bgra_block::<N>(y, u, v, bgra);
    }

    let pairs = y.len() / 2;
    if pairs % (N / 2) > 0 {
        // The last block has some pixels that are already done.
        let start = pairs - N / 2;
        bgra_block::<N>(
            &y[2 * start..],
            &u[start..],
            &v[start..],
            &mut bgra[2 * start * BYTES_PER_PIXEL..],
        );
    }
    if y.len() % 2 > 0 {
        let done = 2 * pairs;
        scalar::bgra_row(
            &y[done..],
            &u[pairs..],
            &v[pairs..],
            &mut bgra[done * BYTES_PER_PIXEL..],
        );
    }
}

/// Converts the first `N` pixels, up to 16.
#[inline]
fn bgra_block<const N: usize>(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
    let mut luma = [0; PIXELS];
    luma[..N].copy_from_slice(&y[..N]);
    let luma: i16x8 = cast(luma);
    let [u, v] = [u, v].map(|plane| {
        let mut samples = [0; PIXELS];
        samples[..N / 2].copy_from_slice(&plane[..N / 2]);
        let samples: i16x8 = cast(u8x16::unpack_low(cast(samples), u8x16::ZERO));
        samples - i16x8::splat(128)
    });

    // Even and odd pixels, so that each lane matches one sample of U and V.
    let shifted: i16x8 = luma >> 8;
    let (even, odd) = (luma & LOW_BYTES, shifted & LOW_BYTES);
    let [b, g, r] = color_offsets(u, v);
    let color = |offset: i16x8| interleave(even + offset, odd + offset);
    let pixels = pack_pixels(color(b), color(g), color(r));
    let len = N * BYTES_PER_PIXEL;
    bgra[..len].copy_from_slice(&pixels[..len]);
}

/// What to add to Y for B, G and R. 128 is already subtracted from U and V.
#[inline]
pub(crate) fn color_offsets(u: i16x8, v: i16x8) -> [i16x8; 3] {
    [
        u + ((u * i16x8::splat(219)) >> 8),
        (u * i16x8::splat(-48) - v * i16x8::splat(120)) >> 8,
        v + ((v * i16x8::splat(147)) >> 8),
    ]
}

/// Limits the values of the even and odd pixels to bytes, and puts them in order.
#[inline]
pub(crate) fn interleave(even: i16x8, odd: i16x8) -> u8x16 {
    u8x16::unpack_low(u8x16::narrow_i16x8(even, even), u8x16::narrow_i16x8(odd, odd))
}

/// Makes 16 opaque pixels.
#[inline]
pub(crate) fn pack_pixels(b: u8x16, g: u8x16, r: u8x16) -> [u8; BYTES] {
    let (br_low, br_high) = (u8x16::unpack_low(b, r), u8x16::unpack_high(b, r));
    let (g_low, g_high) = (u8x16::unpack_low(g, u8x16::ZERO), u8x16::unpack_high(g, u8x16::ZERO));
    // The alpha is set last, because the compiler makes slow code from an unpack with 255.
    let opaque: u8x16 = cast([[0u8, 0, 0, 0xFF]; 4]);
    cast([
        u8x16::unpack_low(br_low, g_low) | opaque,
        u8x16::unpack_high(br_low, g_low) | opaque,
        u8x16::unpack_low(br_high, g_high) | opaque,
        u8x16::unpack_high(br_high, g_high) | opaque,
    ])
}

/// Converts pixels two at a time.
#[inline]
fn bgra_short_row(y: &[u8], u: &[u8], v: &[u8], bgra: &mut [u8]) {
    let mut y = y.chunks_exact(2);
    let mut bgra = bgra.chunks_exact_mut(2 * BYTES_PER_PIXEL);

    for (((y, u), v), bgra) in y.by_ref().zip(u).zip(v).zip(bgra.by_ref()) {
        let u = i16::from(*u) - 128;
        let v = i16::from(*v) - 128;
        let r = v + ((147 * v) >> 8);
        let g = (-48 * u - 120 * v) >> 8;
        let b = u + ((219 * u) >> 8);

        let pixel = |y: u8| {
            let [b, g, r] = [b, g, r].map(|offset| (i16::from(y) + offset).clamp(0, 255).to_le_bytes()[0]);
            [b, g, r, 0xFF]
        };
        bgra[..BYTES_PER_PIXEL].copy_from_slice(&pixel(y[0]));
        bgra[BYTES_PER_PIXEL..].copy_from_slice(&pixel(y[1]));
    }

    // An odd row ends with half a block, which uses the last chroma sample.
    let last = u.len().saturating_sub(1);
    scalar::bgra_row(y.remainder(), &u[last..], &v[last..], bgra.into_remainder());
}
