//! Vectors of bytes, of 16 with any processor and of 32 with AVX2, for the same algorithms.

use std::ops::{Add, BitAnd, BitOr, BitXor, Sub};

use bytemuck::cast;
use wide::{i16x8, i8x16, u16x8, u8x16};
use xmf_vp9_avx2::{Avx2, I16x16, U8x32};

use crate::lanes::is_empty;
use crate::view::start_of;

/// A vector of unsigned bytes, in halves of 16 (or only one).
pub trait Bytes:
    Copy + Add<Output = Self> + Sub<Output = Self> + BitAnd<Output = Self> + BitOr<Output = Self> + BitXor<Output = Self>
{
    /// What makes such vectors.
    type Source: Copy;
    /// Signed values of 16 bits, for one half of the lanes.
    type Words: Copy + Add<Output = Self::Words> + Sub<Output = Self::Words>;

    /// 16 or 32.
    const LANES: usize;

    fn splat(source: Self::Source, byte: u8) -> Self;

    fn splat_word(source: Self::Source, value: i16) -> Self::Words;

    /// Each byte in eight lanes, for as many bytes as fit.
    fn spread(source: Self::Source, bytes: [u8; 4]) -> Self;

    /// The first samples of the slice.
    fn load(source: Self::Source, samples: &[u8]) -> Self;

    /// Stores the bytes at the start of the slice.
    fn store(self, samples: &mut [u8]);

    /// 16 bytes for each half, by its number.
    fn load_halves<'a>(source: Self::Source, half: impl Fn(usize) -> &'a [u8; 16]) -> Self;

    /// Interleaves the eight bytes at 0 and at 8 for the first half, and at 16 and at 24 for the last one.
    fn load_eights<'a>(source: Self::Source, eight: impl Fn(usize) -> &'a [u8; 8]) -> Self;

    /// The two halves. The last one is the same as the first one if there are only 16 bytes.
    fn halves(self) -> [[u8; 16]; 2];

    fn min(self, other: Self) -> Self;
    fn max(self, other: Self) -> Self;
    fn saturating_add(self, other: Self) -> Self;
    fn saturating_sub(self, other: Self) -> Self;

    /// Adds signed bytes.
    fn saturating_add_signed(self, other: Self) -> Self;

    /// Subtracts signed bytes.
    fn saturating_sub_signed(self, other: Self) -> Self;

    /// 255 where the bytes are equal, and 0 elsewhere.
    fn equals(self, other: Self) -> Self;

    fn is_zero(self) -> bool;

    /// Shifts pairs of bytes.
    fn shift_pairs_right<const SHIFT: i32>(self) -> Self;

    /// Interleaves the first eight bytes of each half.
    fn unpack_low(self, other: Self) -> Self;

    /// Interleaves the last eight bytes of each half.
    fn unpack_high(self, other: Self) -> Self;

    /// The first eight bytes of each half, and the last ones.
    fn widen(self) -> [Self::Words; 2];

    /// Shifts the values that [`widen`](Self::widen) splits, and joins them. They must fit in bytes then.
    fn narrow<const SHIFT: i32>(words: [Self::Words; 2]) -> Self;
}

#[inline(always)]
fn every_byte(value: u8) -> u64 {
    u64::from(value) * 0x0101_0101_0101_0101
}

impl Bytes for u8x16 {
    type Source = ();
    type Words = i16x8;

    const LANES: usize = 16;

    #[inline(always)]
    fn splat((): (), byte: u8) -> Self {
        u8x16::splat(byte)
    }

    #[inline(always)]
    fn splat_word((): (), value: i16) -> i16x8 {
        i16x8::splat(value)
    }

    #[inline(always)]
    fn spread((): (), [first, last, ..]: [u8; 4]) -> Self {
        cast([every_byte(first), every_byte(last)])
    }

    #[inline(always)]
    fn load((): (), samples: &[u8]) -> Self {
        u8x16::new(*start_of(samples))
    }

    #[inline(always)]
    fn store(self, samples: &mut [u8]) {
        samples[..16].copy_from_slice(self.as_array_ref());
    }

    #[inline(always)]
    fn load_halves<'a>((): (), half: impl Fn(usize) -> &'a [u8; 16]) -> Self {
        u8x16::new(*half(0))
    }

    #[inline(always)]
    fn load_eights<'a>((): (), eight: impl Fn(usize) -> &'a [u8; 8]) -> Self {
        // To load them in one vector would take more time, since the compiler does it through memory.
        let load = |at| -> u8x16 { cast([u64::from_le_bytes(*eight(at)), 0]) };
        u8x16::unpack_low(load(0), load(8))
    }

    #[inline(always)]
    fn halves(self) -> [[u8; 16]; 2] {
        [self.to_array(); 2]
    }

    #[inline(always)]
    fn min(self, other: Self) -> Self {
        u8x16::min(self, other)
    }

    #[inline(always)]
    fn max(self, other: Self) -> Self {
        u8x16::max(self, other)
    }

    #[inline(always)]
    fn saturating_add(self, other: Self) -> Self {
        u8x16::saturating_add(self, other)
    }

    #[inline(always)]
    fn saturating_sub(self, other: Self) -> Self {
        u8x16::saturating_sub(self, other)
    }

    #[inline(always)]
    fn saturating_add_signed(self, other: Self) -> Self {
        cast(cast::<_, i8x16>(self).saturating_add(cast(other)))
    }

    #[inline(always)]
    fn saturating_sub_signed(self, other: Self) -> Self {
        cast(cast::<_, i8x16>(self).saturating_sub(cast(other)))
    }

    #[inline(always)]
    fn equals(self, other: Self) -> Self {
        self.cmp_eq(other)
    }

    #[inline(always)]
    fn is_zero(self) -> bool {
        is_empty(!self.cmp_eq(u8x16::ZERO))
    }

    #[inline(always)]
    fn shift_pairs_right<const SHIFT: i32>(self) -> Self {
        cast(cast::<_, u16x8>(self) >> SHIFT)
    }

    #[inline(always)]
    fn unpack_low(self, other: Self) -> Self {
        u8x16::unpack_low(self, other)
    }

    #[inline(always)]
    fn unpack_high(self, other: Self) -> Self {
        u8x16::unpack_high(self, other)
    }

    #[inline(always)]
    fn widen(self) -> [i16x8; 2] {
        [i16x8::from_u8x16_low(self), i16x8::from_u8x16_high(self)]
    }

    #[inline(always)]
    fn narrow<const SHIFT: i32>([first, last]: [i16x8; 2]) -> Self {
        u8x16::narrow_i16x8(first >> SHIFT, last >> SHIFT)
    }
}

impl Bytes for U8x32 {
    type Source = Avx2;
    type Words = I16x16;

    const LANES: usize = 32;

    #[inline(always)]
    fn splat(avx2: Avx2, byte: u8) -> Self {
        avx2.splat(byte)
    }

    #[inline(always)]
    fn splat_word(avx2: Avx2, value: i16) -> I16x16 {
        avx2.splat_i16(value)
    }

    #[inline(always)]
    fn spread(avx2: Avx2, bytes: [u8; 4]) -> Self {
        avx2.spread(bytes)
    }

    #[inline(always)]
    fn load(avx2: Avx2, samples: &[u8]) -> Self {
        avx2.load(start_of(samples))
    }

    #[inline(always)]
    fn store(self, samples: &mut [u8]) {
        samples[..32].copy_from_slice(&self.to_array());
    }

    #[inline(always)]
    fn load_halves<'a>(avx2: Avx2, half: impl Fn(usize) -> &'a [u8; 16]) -> Self {
        avx2.load_halves(half(0), half(1))
    }

    #[inline(always)]
    fn load_eights<'a>(avx2: Avx2, eight: impl Fn(usize) -> &'a [u8; 8]) -> Self {
        let load = |at| u64::from_le_bytes(*eight(at));
        let halves = |at| avx2.from_u64([load(at), 0, load(at + 16), 0]);
        U8x32::unpack_low(halves(0), halves(8))
    }

    #[inline(always)]
    fn halves(self) -> [[u8; 16]; 2] {
        cast(self.to_array())
    }

    #[inline(always)]
    fn min(self, other: Self) -> Self {
        U8x32::min(self, other)
    }

    #[inline(always)]
    fn max(self, other: Self) -> Self {
        U8x32::max(self, other)
    }

    #[inline(always)]
    fn saturating_add(self, other: Self) -> Self {
        U8x32::saturating_add(self, other)
    }

    #[inline(always)]
    fn saturating_sub(self, other: Self) -> Self {
        U8x32::saturating_sub(self, other)
    }

    #[inline(always)]
    fn saturating_add_signed(self, other: Self) -> Self {
        U8x32::saturating_add_signed(self, other)
    }

    #[inline(always)]
    fn saturating_sub_signed(self, other: Self) -> Self {
        U8x32::saturating_sub_signed(self, other)
    }

    #[inline(always)]
    fn equals(self, other: Self) -> Self {
        U8x32::equals(self, other)
    }

    #[inline(always)]
    fn is_zero(self) -> bool {
        U8x32::is_zero(self)
    }

    #[inline(always)]
    fn shift_pairs_right<const SHIFT: i32>(self) -> Self {
        U8x32::shift_pairs_right::<SHIFT>(self)
    }

    #[inline(always)]
    fn unpack_low(self, other: Self) -> Self {
        U8x32::unpack_low(self, other)
    }

    #[inline(always)]
    fn unpack_high(self, other: Self) -> Self {
        U8x32::unpack_high(self, other)
    }

    #[inline(always)]
    fn widen(self) -> [I16x16; 2] {
        U8x32::widen(self)
    }

    #[inline(always)]
    fn narrow<const SHIFT: i32>([first, last]: [I16x16; 2]) -> Self {
        first.shift_right::<SHIFT>().narrow(last.shift_right::<SHIFT>())
    }
}
