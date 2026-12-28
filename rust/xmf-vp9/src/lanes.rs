//! Vectors of 16-bit values, and the products of two of them.

use std::ops::{Add, Sub};

use bytemuck::cast;
use wide::{i16x8, i32x4, i32x8, u8x16};

/// Eight values of 32 bits.
#[derive(Clone, Copy)]
pub struct Sums([i32x4; 2]);

impl Sums {
    /// Adds half of `1 << SHIFT`, and removes this scale. The results must have 16 bits.
    #[inline(always)]
    pub fn round<const SHIFT: i32>(self) -> i16x8 {
        let round = i32x4::splat(1 << (SHIFT - 1));
        pack(self.0.map(|sums| (sums + round) >> SHIFT))
    }
}

impl Add for Sums {
    type Output = Self;
    #[inline(always)]
    fn add(self, other: Self) -> Self {
        Sums([self.0[0] + other.0[0], self.0[1] + other.0[1]])
    }
}

impl Sub for Sums {
    type Output = Self;
    #[inline(always)]
    fn sub(self, other: Self) -> Self {
        Sums([self.0[0] - other.0[0], self.0[1] - other.0[1]])
    }
}

/// Two vectors whose lanes are interleaved.
#[derive(Clone, Copy)]
pub struct Pairs([i16x8; 2]);

impl Pairs {
    #[inline(always)]
    pub fn new(a: i16x8, b: i16x8) -> Self {
        // The compiler sees that this only interleaves.
        let ([a0, a1], [b0, b1]) = (widen_unsigned(a), widen_unsigned(b));
        Pairs([cast(a0 | b0 << 16), cast(a1 | b1 << 16)])
    }

    /// The first four lanes of both vectors.
    #[inline(always)]
    pub fn first(self) -> i16x8 {
        self.0[0]
    }

    /// The last four lanes of both vectors.
    #[inline(always)]
    pub fn last(self) -> i16x8 {
        self.0[1]
    }

    /// `a * by_a + b * by_b`
    #[inline(always)]
    pub fn dot(self, by_a: i32, by_b: i32) -> Sums {
        let (a, b) = (by_a as i16, by_b as i16);
        let by = i16x8::new([a, b, a, b, a, b, a, b]);
        Sums(self.0.map(|pairs| pairs.dot(by)))
    }
}

#[inline(always)]
fn widen_unsigned(values: i16x8) -> [i32x4; 2] {
    cast(i32x8::from_u16x8(cast(values)))
}

/// Limits the values to 16 bits.
#[inline(always)]
pub fn pack(values: [i32x4; 2]) -> i16x8 {
    i16x8::from_i32x8_saturate(cast(values))
}

/// The first eight values.
#[inline(always)]
pub fn load(values: &[i16]) -> i16x8 {
    i16x8::new(values[..8].try_into().expect("the slice has this length"))
}

/// The first eight values, limited to 16 bits.
#[inline(always)]
pub fn load_narrow(values: &[i32]) -> i16x8 {
    let values: [i32; 8] = values[..8].try_into().expect("the slice has this length");
    i16x8::from_i32x8_saturate(i32x8::new(values))
}

/// The first `N` samples, up to eight. The other lanes are zeros.
#[inline(always)]
pub fn load_samples<const N: usize>(samples: &[u8]) -> i16x8 {
    let mut bytes = [0; 16];
    bytes[..N].copy_from_slice(&samples[..N]);
    i16x8::from_u8x16_low(u8x16::new(bytes))
}

/// Stores eight samples, limited to 8 bits.
#[inline(always)]
pub fn store_samples(samples: i16x8, out: &mut [u8]) {
    let bytes = u8x16::narrow_i16x8(samples, samples).to_array();
    out[..8].copy_from_slice(&bytes[..8]);
}

/// Stores eight values.
#[inline(always)]
pub fn store_wide(values: i16x8, out: &mut [i32]) {
    out[..8].copy_from_slice(i32x8::from_i16x8(values).as_array_ref());
}

/// The first four values.
#[inline(always)]
pub fn widen_low(values: i16x8) -> [i32; 4] {
    let [low, _]: [i32x4; 2] = cast(i32x8::from_i16x8(values));
    low.to_array()
}

/// Swaps the rows and the columns of 4x4 values, in the first four lanes.
#[inline(always)]
pub fn swap4(x: [i16x8; 4]) -> [i16x8; 4] {
    let even = Pairs::new(x[0], x[2]).first();
    let odd = Pairs::new(x[1], x[3]).first();
    let pairs = Pairs::new(even, odd);
    let ([y0, y1], [y2, y3]): ([u64; 2], [u64; 2]) = (cast(pairs.first()), cast(pairs.last()));
    [y0, y1, y2, y3].map(|line| cast([line, 0]))
}
