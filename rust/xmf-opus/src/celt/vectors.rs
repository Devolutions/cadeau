//! Sums of products, with four lanes.
//!
//! The order of the additions is that of the SSE code of libopus, because it changes the last bits of the results.

use wide::f32x4;

#[inline(always)]
pub(crate) fn load(values: &[f32]) -> f32x4 {
    f32x4::new(values[..4].try_into().expect("four values"))
}

/// Adds the lanes.
#[inline(always)]
fn sum(lanes: f32x4) -> f32 {
    let [a, b, c, d] = lanes.to_array();
    (a + c) + (b + d)
}

/// The largest absolute value, or `None` if there is something that is not a number.
#[inline]
pub(crate) fn loudest(x: &[f32]) -> Option<f32> {
    // For numbers that are not negative, the bits have the same order.
    let bits = x
        .iter()
        .fold(0, |max: i32, x| max.max((x.to_bits() & 0x7fff_ffff) as i32));
    let loudest = f32::from_bits(bits as u32);
    (!loudest.is_nan()).then_some(loudest)
}

/// The sum of the absolute values of each signal. All have the same length.
///
/// Each addition waits for the one before, so that four sums together take the time of one.
pub(crate) fn absolute_sums(signals: [&[f32]; 4]) -> [f32; 4] {
    let len = signals[0].len();
    let signals = signals.map(|x| &x[..len]);
    let mut sums = f32x4::ZERO;
    let whole = len & !3;
    for i in (0..whole).step_by(4) {
        for values in f32x4::transpose(signals.map(|x| load(&x[i..]))) {
            sums += values.abs();
        }
    }
    let mut sums = sums.to_array();
    for (sum, x) in sums.iter_mut().zip(signals) {
        for x in &x[whole..] {
            *sum += x.abs();
        }
    }
    sums
}

#[inline]
pub(crate) fn inner_product(x: &[f32], y: &[f32]) -> f32 {
    let y = &y[..x.len()];
    let mut lanes = f32x4::ZERO;
    let (x4, y4) = (x.chunks_exact(4), y.chunks_exact(4));
    let (x_rest, y_rest) = (x4.remainder(), y4.remainder());
    for (x, y) in x4.zip(y4) {
        lanes += load(x) * load(y);
    }
    let mut total = sum(lanes);
    for (x, y) in x_rest.iter().zip(y_rest) {
        total += x * y;
    }
    total
}

/// Two inner products with the same `x`.
#[inline]
pub(crate) fn dual_inner_product(x: &[f32], y1: &[f32], y2: &[f32]) -> (f32, f32) {
    let (y1, y2) = (&y1[..x.len()], &y2[..x.len()]);
    let mut lanes1 = f32x4::ZERO;
    let mut lanes2 = f32x4::ZERO;
    let (x4, y14, y24) = (x.chunks_exact(4), y1.chunks_exact(4), y2.chunks_exact(4));
    let (x_rest, y1_rest, y2_rest) = (x4.remainder(), y14.remainder(), y24.remainder());
    for ((x, y1), y2) in x4.zip(y14).zip(y24) {
        let x = load(x);
        lanes1 += x * load(y1);
        lanes2 += x * load(y2);
    }
    let (mut total1, mut total2) = (sum(lanes1), sum(lanes2));
    for ((x, y1), y2) in x_rest.iter().zip(y1_rest).zip(y2_rest) {
        total1 += x * y1;
        total2 += x * y2;
    }
    (total1, total2)
}

/// Adds to `start` the inner products of `x` with `y[0..]`, `y[1..]`, `y[2..]` and `y[3..]`.
#[inline]
pub(crate) fn correlate4(x: &[f32], y: &[f32], start: f32x4) -> f32x4 {
    let y = &y[..x.len() + 3];
    let mut sum1 = start;
    let mut sum2 = f32x4::ZERO;
    let x4 = x.chunks_exact(4);
    let rest = x4.remainder();
    let y_rest = &y[x.len() - rest.len()..];
    for (x, y) in x4.zip(y.windows(7).step_by(4)) {
        sum1 += f32x4::splat(x[0]) * load(y);
        sum2 += f32x4::splat(x[1]) * load(&y[1..]);
        sum1 += f32x4::splat(x[2]) * load(&y[2..]);
        sum2 += f32x4::splat(x[3]) * load(&y[3..]);
    }
    if let Some(&x) = rest.first() {
        sum1 += f32x4::splat(x) * load(y_rest);
    }
    if let Some(&x) = rest.get(1) {
        sum2 += f32x4::splat(x) * load(&y_rest[1..]);
    }
    if let Some(&x) = rest.get(2) {
        sum1 += f32x4::splat(x) * load(&y_rest[2..]);
    }
    sum1 + sum2
}

/// The inner products of `x` with `y` at every offset of `out`.
pub(crate) fn correlate(x: &[f32], y: &[f32], out: &mut [f32]) {
    let mut chunks = out.chunks_exact_mut(4);
    let mut offset = 0;
    for out in &mut chunks {
        out.copy_from_slice(&correlate4(x, &y[offset..], f32x4::ZERO).to_array());
        offset += 4;
    }
    for out in chunks.into_remainder() {
        *out = inner_product(x, &y[offset..]);
        offset += 1;
    }
}
