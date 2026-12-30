//! Inverse transforms of one dimension: section 7.13.2 of the specification.
//!
//! The steps have the order of the specification, where `N` is the length.

use super::lanes::{Lanes, Range};

/// `cos128()`: `4096 * cos(angle * PI / 128)`, for angles from 0 to 255.
pub(super) const fn cos128(angle: usize) -> i32 {
    #[rustfmt::skip]
    const TABLE: [i32; 65] = [
        4096, 4095, 4091, 4085, 4076, 4065, 4052, 4036, 4017, 3996, 3973, 3948, 3920, 3889, 3857, 3822, 3784, 3745,
        3703, 3659, 3612, 3564, 3513, 3461, 3406, 3349, 3290, 3229, 3166, 3102, 3035, 2967, 2896, 2824, 2751, 2675,
        2598, 2520, 2440, 2359, 2276, 2191, 2106, 2019, 1931, 1842, 1751, 1660, 1567, 1474, 1380, 1285, 1189, 1092,
        995, 897, 799, 700, 601, 501, 401, 301, 201, 101, 0,
    ];
    let angle = angle % 256;
    match angle {
        0..=64 => TABLE[angle],
        65..=128 => -TABLE[128 - angle],
        129..=192 => -TABLE[angle - 128],
        _ => TABLE[256 - angle],
    }
}

pub(super) const fn sin128(angle: usize) -> i32 {
    cos128(angle + 192)
}

/// `brev()`: the lowest `count` bits in the reverse order.
pub(super) const fn reverse_bits(count: u32, value: usize) -> usize {
    value.reverse_bits() >> (usize::BITS - count)
}

/// Rotates two values: `B(a, b, angle, 0)` in the specification.
#[inline(always)]
fn rotate<L: Lanes>(t: &mut [L], a: usize, b: usize, angle: usize) {
    [t[a], t[b]] = L::rotate(t[a], t[b], cos128(angle), sin128(angle));
}

/// Rotates two values, then swaps them: `B(a, b, angle, 1)`.
#[inline(always)]
fn rotate_and_swap<L: Lanes>(t: &mut [L], a: usize, b: usize, angle: usize) {
    [t[b], t[a]] = L::rotate(t[a], t[b], cos128(angle), sin128(angle));
}

/// The sum in `a`, and the difference in `b`: `H(a, b, 0)`, or `H(b, a, 0)` when `is_swapped`.
#[inline(always)]
fn add<L: Lanes>(t: &mut [L], a: usize, b: usize, is_swapped: bool, range: Range) {
    let (a, b) = if is_swapped { (b, a) } else { (a, b) };
    [t[a], t[b]] = t[a].sum_and_difference(t[b], range);
}

/// Inverse cosine transform.
#[inline(always)]
pub fn dct<L: Lanes, const N: usize>(input: &[L; N], range: Range) -> [L; N] {
    let mut t = *input;
    for (index, value) in t.iter_mut().enumerate() {
        *value = input[reverse_bits(N.ilog2(), index)];
    }
    let t = &mut t;
    if N == 64 {
        (0..16).for_each(|i| rotate(t, 32 + i, 63 - i, 63 - 4 * reverse_bits(4, i)));
    }
    if N >= 32 {
        (0..8).for_each(|i| rotate(t, 16 + i, 31 - i, 6 + 8 * reverse_bits(3, 7 - i)));
    }
    if N == 64 {
        (0..16).for_each(|i| add(t, 32 + i * 2, 33 + i * 2, i % 2 == 1, range));
    }
    if N >= 16 {
        (0..4).for_each(|i| rotate(t, 8 + i, 15 - i, 12 + 16 * reverse_bits(2, 3 - i)));
    }
    if N >= 32 {
        (0..8).for_each(|i| add(t, 16 + 2 * i, 17 + 2 * i, i % 2 == 1, range));
    }
    if N == 64 {
        for (i, j) in pairs::<4, 2>() {
            rotate_and_swap(t, 62 - i * 4 - j, 33 + i * 4 + j, 60 - 16 * reverse_bits(2, i) + 64 * j);
        }
    }
    if N >= 8 {
        (0..2).for_each(|i| rotate(t, 4 + i, 7 - i, 56 - 32 * i));
    }
    if N >= 16 {
        (0..4).for_each(|i| add(t, 8 + 2 * i, 9 + 2 * i, i % 2 == 1, range));
    }
    if N >= 32 {
        for (i, j) in pairs::<2, 2>() {
            rotate_and_swap(t, 30 - 4 * i - j, 17 + 4 * i + j, 24 + 64 * j + 32 * (1 - i));
        }
    }
    if N == 64 {
        pairs::<8, 2>().for_each(|(i, j)| add(t, 32 + i * 4 + j, 35 + i * 4 - j, i % 2 == 1, range));
    }
    rotate_and_swap(t, 0, 1, 32);
    rotate(t, 2, 3, 48);
    if N >= 8 {
        (0..2).for_each(|i| add(t, 4 + 2 * i, 5 + 2 * i, i == 1, range));
    }
    if N >= 16 {
        (0..2).for_each(|i| rotate_and_swap(t, 14 - i, 9 + i, 48 + 64 * i));
    }
    if N >= 32 {
        pairs::<4, 2>().for_each(|(i, j)| add(t, 16 + 4 * i + j, 19 + 4 * i - j, i % 2 == 1, range));
    }
    if N == 64 {
        for (i, j) in pairs::<2, 4>() {
            rotate_and_swap(t, 61 - i * 8 - j, 34 + i * 8 + j, 56 - i * 32 + (j >> 1) * 64);
        }
    }
    (0..2).for_each(|i| add(t, i, 3 - i, false, range));
    if N >= 8 {
        rotate_and_swap(t, 6, 5, 32);
    }
    if N >= 16 {
        pairs::<2, 2>().for_each(|(i, j)| add(t, 8 + 4 * i + j, 11 + 4 * i - j, i == 1, range));
    }
    if N >= 32 {
        (0..4).for_each(|i| rotate_and_swap(t, 29 - i, 18 + i, 48 + (i >> 1) * 64));
    }
    if N == 64 {
        pairs::<4, 4>().for_each(|(i, j)| add(t, 32 + 8 * i + j, 39 + 8 * i - j, i % 2 == 1, range));
    }
    if N >= 8 {
        (0..4).for_each(|i| add(t, i, 7 - i, false, range));
    }
    if N >= 16 {
        (0..2).for_each(|i| rotate_and_swap(t, 13 - i, 10 + i, 32));
    }
    if N >= 32 {
        pairs::<2, 4>().for_each(|(i, j)| add(t, 16 + i * 8 + j, 23 + i * 8 - j, i == 1, range));
    }
    if N == 64 {
        (0..8).for_each(|i| rotate_and_swap(t, 59 - i, 36 + i, if i < 4 { 48 } else { 112 }));
    }
    if N >= 16 {
        (0..8).for_each(|i| add(t, i, 15 - i, false, range));
    }
    if N >= 32 {
        (0..4).for_each(|i| rotate_and_swap(t, 27 - i, 20 + i, 32));
    }
    if N == 64 {
        for i in 0..8 {
            add(t, 32 + i, 47 - i, false, range);
            add(t, 48 + i, 63 - i, true, range);
        }
    }
    if N >= 32 {
        (0..16).for_each(|i| add(t, i, 31 - i, false, range));
    }
    if N == 64 {
        (0..8).for_each(|i| rotate_and_swap(t, 55 - i, 40 + i, 32));
        (0..32).for_each(|i| add(t, i, 63 - i, false, range));
    }
    *t
}

/// All the pairs `(i, j)` with `i < I` and `j < J`.
#[inline(always)]
pub(super) fn pairs<const I: usize, const J: usize>() -> impl Iterator<Item = (usize, usize)> {
    (0..I).flat_map(|i| (0..J).map(move |j| (i, j)))
}

/// Inverse sine transform with 4 values.
#[inline(always)]
pub fn adst4<L: Lanes>(t: &[L; 4]) -> [L; 4] {
    /// `4096 * sin(i * PI / 9) * sqrt(8) / 3`, from 1.
    const SIN: [i32; 4] = [1321, 2482, 3344, 3803];
    let [x0, x1, x2, x3] = *t;
    let out0 = L::combine([x0, x1, x2, x3], [SIN[0], SIN[2], SIN[3], SIN[1]]);
    let out1 = L::combine([x0, x1, x2, x3], [SIN[1], SIN[2], -SIN[0], -SIN[3]]);
    let out2 = L::combine([x0, x2, x3, L::ZERO], [SIN[2], -SIN[2], SIN[2], 0]);
    let out3 = L::combine(
        [x0, x1, x2, x3],
        [SIN[0] + SIN[1], -SIN[2], SIN[3] - SIN[0], SIN[1] - SIN[3]],
    );
    [out0, out1, out2, out3]
}

/// Inverse sine transform with 8 values.
#[inline(always)]
pub fn adst8<L: Lanes>(input: &[L; 8], range: Range) -> [L; 8] {
    let t = &mut adst_input(input);
    (0..4).for_each(|i| rotate_and_swap(t, 2 * i, 2 * i + 1, 60 - 16 * i));
    (0..4).for_each(|i| add(t, i, 4 + i, false, range));
    (0..2).for_each(|i| rotate_and_swap(t, 4 + 3 * i, 5 + i, 48 - 32 * i));
    pairs::<2, 2>().for_each(|(i, j)| add(t, 4 * j + i, 2 + 4 * j + i, false, range));
    (0..2).for_each(|i| rotate_and_swap(t, 2 + 4 * i, 3 + 4 * i, 32));
    adst_output(t)
}

/// Inverse sine transform with 16 values.
#[inline(always)]
pub fn adst16<L: Lanes>(input: &[L; 16], range: Range) -> [L; 16] {
    let t = &mut adst_input(input);
    (0..8).for_each(|i| rotate_and_swap(t, 2 * i, 2 * i + 1, 62 - 8 * i));
    (0..8).for_each(|i| add(t, i, 8 + i, false, range));
    for i in 0..2 {
        rotate_and_swap(t, 8 + 2 * i, 9 + 2 * i, 56 - 32 * i);
        rotate_and_swap(t, 13 + 2 * i, 12 + 2 * i, 8 + 32 * i);
    }
    pairs::<4, 2>().for_each(|(i, j)| add(t, 8 * j + i, 4 + 8 * j + i, false, range));
    pairs::<2, 2>().for_each(|(i, j)| rotate_and_swap(t, 4 + 8 * j + 3 * i, 5 + 8 * j + i, 48 - 32 * i));
    pairs::<2, 4>().for_each(|(i, j)| add(t, 4 * j + i, 2 + 4 * j + i, false, range));
    (0..4).for_each(|i| rotate_and_swap(t, 2 + 4 * i, 3 + 4 * i, 32));
    adst_output(t)
}

/// Inverse ADST input array permutation process.
#[inline(always)]
fn adst_input<L: Lanes, const N: usize>(input: &[L; N]) -> [L; N] {
    let mut t = *input;
    for (index, value) in t.iter_mut().enumerate() {
        *value = input[if index % 2 == 1 { index - 1 } else { N - 1 - index }];
    }
    t
}

/// Inverse ADST output array permutation process.
#[inline(always)]
fn adst_output<L: Lanes, const N: usize>(t: &[L; N]) -> [L; N] {
    let mut out = *t;
    for (index, value) in out.iter_mut().enumerate() {
        let gray = index ^ (index >> 1);
        let value_in = t[reverse_bits(N.ilog2(), gray)];
        *value = if index % 2 == 1 { value_in.negate() } else { value_in };
    }
    out
}
