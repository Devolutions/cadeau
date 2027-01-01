//! Vectors of 32 bytes for `xmf-vp9` and `xmf-h264`, on processors with AVX2.
//!
//! This crate has all the `unsafe` code of the codecs, and nothing else of them. All its functions are safe:
//!
//! - A vector only comes from an [`Avx2`] or from other vectors, and an [`Avx2`] only exists on a processor with these
//!   instructions.
//! - Memory is only read and written through references to arrays of the right length.
//!
//! The compiler only uses the instructions inside of [`Avx2::run`]. All that runs there must have the attribute
//! `#[inline(always)]`. Elsewhere, the operations give the same results, but each one is a call. So a closure needs this
//! attribute too, and stable Rust only accepts it on a closure that is an argument, not on one in a `let`.

#![allow(clippy::inline_always)]
// Without the instructions, there is nothing to call the functions with.
#![cfg_attr(
    not(all(target_arch = "x86_64", feature = "detect")),
    allow(unreachable_code, unused_variables)
)]

use std::ops::{Add, BitAnd, BitOr, BitXor, Sub};

/// What is in a vector, or in the proof that there can be one. Without the instructions, there is neither.
#[cfg(all(target_arch = "x86_64", feature = "detect"))]
mod available {
    pub(crate) use std::arch::x86_64::*;
    pub(crate) use std::mem::transmute;

    pub(crate) type Register = __m256i;
    pub(crate) type HalfRegister = __m128i;
    pub(crate) type Proof = ();
}
#[cfg(not(all(target_arch = "x86_64", feature = "detect")))]
mod available {
    pub(crate) type Register = std::convert::Infallible;
    pub(crate) type HalfRegister = std::convert::Infallible;
    pub(crate) type Proof = std::convert::Infallible;
}

#[allow(clippy::wildcard_imports)]
use available::*;

/// Proof that the processor has the instructions.
#[derive(Clone, Copy, Debug)]
pub struct Avx2(Proof);

/// 32 bytes.
#[derive(Clone, Copy, Debug)]
pub struct U8x32(Register);

/// 16 bytes, to make 16 values of 16 bits or from them.
#[derive(Clone, Copy, Debug)]
pub struct U8x16(HalfRegister);

/// 16 signed values of 16 bits.
#[derive(Clone, Copy, Debug)]
pub struct I16x16(Register);

/// Eight signed values of 32 bits.
#[derive(Clone, Copy, Debug)]
pub struct I32x8(Register);

/// Four unsigned values of 64 bits.
#[derive(Clone, Copy, Debug)]
pub struct U64x4(Register);

/// Work for [`Avx2::run`].
pub trait Work {
    type Output;

    /// Does the work. This must have the attribute `#[inline(always)]`.
    fn run(self, avx2: Avx2) -> Self::Output;
}

impl Avx2 {
    /// Looks for the instructions. The standard library remembers the answer.
    #[inline(always)]
    pub fn detect() -> Option<Self> {
        #[cfg(all(target_arch = "x86_64", feature = "detect"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return Some(Avx2(()));
        }
        None
    }
}

/// Defines functions that call instructions, for a type that only exists if the processor has them.
macro_rules! instructions {
    ($type:ident: $(
        $(#[$attribute:meta])*
        $name:ident $(<const $constant:ident>)? ($self:ident $(, $argument:ident: $argument_type:ty)*)
            -> $output:ty { $body:expr }
    )*) => {
        impl $type {
            $(
                $(#[$attribute])*
                #[inline(always)]
                #[must_use]
                #[cfg(all(target_arch = "x86_64", feature = "detect"))]
                pub fn $name $(<const $constant: i32>)? ($self $(, $argument: $argument_type)*) -> $output {
                    // SAFETY: the processor has the instructions, because `self` exists. This is all that they need: they
                    // work on values, and not on memory. The arrays of `transmute` have the size of a vector, and any
                    // bits are valid values for both.
                    unsafe { $body }
                }

                $(#[$attribute])*
                #[inline(always)]
                #[must_use]
                #[cfg(not(all(target_arch = "x86_64", feature = "detect")))]
                pub fn $name $(<const $constant: i32>)? ($self $(, $argument: $argument_type)*) -> $output {
                    match $self.0 {}
                }
            )*
        }
    };
}

instructions! { Avx2:
    load(self, bytes: &[u8; 32]) -> U8x32 { U8x32(transmute::<[u8; 32], __m256i>(*bytes)) }

    /// 16 bytes for each half.
    load_halves(self, first: &[u8; 16], last: &[u8; 16]) -> U8x32 {
        U8x32(transmute::<[[u8; 16]; 2], __m256i>([*first, *last]))
    }

    /// Values of eight bytes.
    from_u64(self, values: [u64; 4]) -> U8x32 { U8x32(transmute::<[u64; 4], __m256i>(values)) }

    /// Values of four bytes.
    from_u32(self, values: [u32; 8]) -> U8x32 { U8x32(transmute::<[u32; 8], __m256i>(values)) }

    /// The same byte in all the lanes.
    splat(self, byte: u8) -> U8x32 { U8x32(_mm256_set1_epi8(i8::from_le_bytes([byte]))) }

    /// The same four bytes in all the lanes.
    splat_four(self, bytes: [u8; 4]) -> U8x32 { U8x32(_mm256_set1_epi32(i32::from_le_bytes(bytes))) }

    /// The same value in all the lanes.
    splat_i16(self, value: i16) -> I16x16 { I16x16(_mm256_set1_epi16(value)) }

    zeros_i32(self) -> I32x8 { I32x8(_mm256_setzero_si256()) }
}

impl Avx2 {
    /// Each byte in the eight lanes of a quarter.
    #[inline(always)]
    #[must_use]
    pub fn spread(self, bytes: [u8; 4]) -> U8x32 {
        let positions = [0, 1, 2, 3].map(|i| i * 0x0101_0101_0101_0101);
        self.splat_four(bytes).shuffle(self.from_u64(positions))
    }

    /// Does work that is compiled for the instructions.
    #[inline(always)]
    pub fn run<W: Work>(self, work: W) -> W::Output {
        #[cfg(all(target_arch = "x86_64", feature = "detect"))]
        #[target_feature(enable = "avx2")]
        unsafe fn run<W: Work>(avx2: Avx2, work: W) -> W::Output {
            work.run(avx2)
        }
        #[cfg(all(target_arch = "x86_64", feature = "detect"))]
        // SAFETY: the processor has the instructions, because `self` exists.
        unsafe {
            run(self, work)
        }
        #[cfg(not(all(target_arch = "x86_64", feature = "detect")))]
        match self.0 {}
    }
}

instructions! { U8x32:
    to_array(self) -> [u8; 32] { transmute::<__m256i, [u8; 32]>(self.0) }

    /// The smaller ones.
    min(self, other: Self) -> Self { U8x32(_mm256_min_epu8(self.0, other.0)) }

    /// The larger ones.
    max(self, other: Self) -> Self { U8x32(_mm256_max_epu8(self.0, other.0)) }

    saturating_add(self, other: Self) -> Self { U8x32(_mm256_adds_epu8(self.0, other.0)) }

    saturating_sub(self, other: Self) -> Self { U8x32(_mm256_subs_epu8(self.0, other.0)) }

    /// Adds the bytes as signed values.
    saturating_add_signed(self, other: Self) -> Self { U8x32(_mm256_adds_epi8(self.0, other.0)) }

    /// Subtracts the bytes as signed values.
    saturating_sub_signed(self, other: Self) -> Self { U8x32(_mm256_subs_epi8(self.0, other.0)) }

    /// 255 where the bytes are equal, and 0 elsewhere.
    equals(self, other: Self) -> Self { U8x32(_mm256_cmpeq_epi8(self.0, other.0)) }

    /// Another vector, with 0 in all the lanes.
    zeros(self) -> Self { U8x32(_mm256_setzero_si256()) }

    is_zero(self) -> bool { _mm256_testz_si256(self.0, self.0) == 1 }

    /// Shifts pairs of bytes, as values of 16 bits.
    shift_pairs_right<const SHIFT>(self) -> Self { U8x32(_mm256_srli_epi16::<SHIFT>(self.0)) }

    /// Interleaves the first eight bytes of each half.
    unpack_low(self, other: Self) -> Self { U8x32(_mm256_unpacklo_epi8(self.0, other.0)) }

    /// Interleaves the last eight bytes of each half.
    unpack_high(self, other: Self) -> Self { U8x32(_mm256_unpackhi_epi8(self.0, other.0)) }

    /// The first eight bytes of each half of both vectors.
    first_quarters(self, other: Self) -> Self { U8x32(_mm256_unpacklo_epi64(self.0, other.0)) }

    /// The last eight bytes of each half of both vectors.
    last_quarters(self, other: Self) -> Self { U8x32(_mm256_unpackhi_epi64(self.0, other.0)) }

    /// The bytes from `START` in each half, followed by the first ones of the other vector.
    from_byte<const START>(self, other: Self) -> Self { U8x32(_mm256_alignr_epi8::<START>(other.0, self.0)) }

    /// The bytes at the given positions, separately for each half. The positions must be under 16, or 255 to get 0.
    shuffle(self, positions: Self) -> Self { U8x32(_mm256_shuffle_epi8(self.0, positions.0)) }

    /// The last half, then the first half of the other vector.
    last_and_first(self, other: Self) -> Self { U8x32(_mm256_permute2x128_si256::<0x21>(self.0, other.0)) }

    /// Multiplies the bytes with signed ones, and adds the products of each pair of neighbors, limited to 16 bits.
    dot(self, signed: Self) -> I16x16 { I16x16(_mm256_maddubs_epi16(self.0, signed.0)) }

    /// The averages, rounded up.
    average(self, other: Self) -> Self { U8x32(_mm256_avg_epu8(self.0, other.0)) }

    /// The sums of eight absolute differences, in every second value.
    absolute_differences(self, other: Self) -> I32x8 { I32x8(_mm256_sad_epu8(self.0, other.0)) }
}

impl U8x32 {
    /// The bytes as unsigned values of 16 bits: the first eight of each half, then the others.
    #[inline(always)]
    #[must_use]
    pub fn widen(self) -> [I16x16; 2] {
        let zero = self.zeros();
        [I16x16(self.unpack_low(zero).0), I16x16(self.unpack_high(zero).0)]
    }
}

instructions! { I16x16:
    shift_right<const SHIFT>(self) -> Self { I16x16(_mm256_srai_epi16::<SHIFT>(self.0)) }

    saturating_add(self, other: Self) -> Self { I16x16(_mm256_adds_epi16(self.0, other.0)) }

    /// The smaller ones.
    min(self, other: Self) -> Self { I16x16(_mm256_min_epi16(self.0, other.0)) }

    /// The larger ones.
    max(self, other: Self) -> Self { I16x16(_mm256_max_epi16(self.0, other.0)) }

    /// `self * other / (1 << 15)`, rounded.
    multiply_high(self, other: Self) -> Self { I16x16(_mm256_mulhrs_epi16(self.0, other.0)) }

    /// Limits the values to bytes. This is the reverse of [`U8x32::widen`].
    narrow(self, last: Self) -> U8x32 { U8x32(_mm256_packus_epi16(self.0, last.0)) }

    /// The first four values of each half of both vectors.
    first_quarters(self, other: Self) -> Self { I16x16(_mm256_unpacklo_epi64(self.0, other.0)) }

    /// The last four values of each half of both vectors.
    last_quarters(self, other: Self) -> Self { I16x16(_mm256_unpackhi_epi64(self.0, other.0)) }

    /// Adds the products of each pair of neighbors.
    dot(self, other: Self) -> I32x8 { I32x8(_mm256_madd_epi16(self.0, other.0)) }

    plus(self, other: Self) -> Self { I16x16(_mm256_add_epi16(self.0, other.0)) }

    minus(self, other: Self) -> Self { I16x16(_mm256_sub_epi16(self.0, other.0)) }
}

instructions! { I32x8:
    to_array(self) -> [i32; 8] { transmute::<__m256i, [i32; 8]>(self.0) }

    plus(self, other: Self) -> Self { I32x8(_mm256_add_epi32(self.0, other.0)) }

    minus(self, other: Self) -> Self { I32x8(_mm256_sub_epi32(self.0, other.0)) }

    shift_right<const SHIFT>(self) -> Self { I32x8(_mm256_srai_epi32::<SHIFT>(self.0)) }

    /// Limits the values to 16 bits. The first four of each vector come first, then the others.
    narrow(self, last: Self) -> I16x16 { I16x16(_mm256_packs_epi32(self.0, last.0)) }

    /// The odd values, as unsigned ones.
    odd(self) -> U64x4 { U64x4(_mm256_srli_epi64::<32>(self.0)) }

    /// The even values as unsigned ones, when the odd values of the other vector are 0.
    even(self, zeros: Self) -> U64x4 { U64x4(_mm256_blend_epi32::<0b1010_1010>(self.0, zeros.0)) }

    /// Another vector, with the same value in all the lanes.
    filled_with(self, value: i32) -> Self { I32x8(_mm256_set1_epi32(value)) }
}

instructions! { U64x4:
    to_array(self) -> [u64; 4] { transmute::<__m256i, [u64; 4]>(self.0) }

    plus(self, other: Self) -> Self { U64x4(_mm256_add_epi64(self.0, other.0)) }
}

impl I16x16 {
    /// The bytes of the values, in little-endian order.
    #[inline(always)]
    #[must_use]
    pub fn to_bytes(self) -> U8x32 {
        U8x32(self.0)
    }
}

instructions! { U8x32:
    plus(self, other: Self) -> Self { U8x32(_mm256_add_epi8(self.0, other.0)) }

    minus(self, other: Self) -> Self { U8x32(_mm256_sub_epi8(self.0, other.0)) }

    both(self, other: Self) -> Self { U8x32(_mm256_and_si256(self.0, other.0)) }

    either(self, other: Self) -> Self { U8x32(_mm256_or_si256(self.0, other.0)) }

    differing(self, other: Self) -> Self { U8x32(_mm256_xor_si256(self.0, other.0)) }
}

instructions! { Avx2:
    load_16(self, bytes: &[u8; 16]) -> U8x16 { U8x16(transmute::<[u8; 16], __m128i>(*bytes)) }

    from_i16(self, values: [i16; 16]) -> I16x16 { I16x16(transmute::<[i16; 16], __m256i>(values)) }

    from_i32(self, values: [i32; 8]) -> I32x8 { I32x8(transmute::<[i32; 8], __m256i>(values)) }

    zeros_u64(self) -> U64x4 { U64x4(_mm256_setzero_si256()) }
}

instructions! { U8x16:
    to_array(self) -> [u8; 16] { transmute::<__m128i, [u8; 16]>(self.0) }

    /// Unsigned values of 16 bits, in the same order.
    widen(self) -> I16x16 { I16x16(_mm256_cvtepu8_epi16(self.0)) }

    /// The averages, rounded up.
    average(self, other: Self) -> Self { U8x16(_mm_avg_epu8(self.0, other.0)) }

    /// The bytes twice, once in each half.
    twice(self) -> U8x32 { U8x32(_mm256_broadcastsi128_si256(self.0)) }
}

instructions! { U8x32:
    first_half(self) -> U8x16 { U8x16(_mm256_castsi256_si128(self.0)) }

    last_half(self) -> U8x16 { U8x16(_mm256_extracti128_si256::<1>(self.0)) }

    /// [`high_bits`](Self::high_bits) as a signed value.
    signs(self) -> i32 { _mm256_movemask_epi8(self.0) }
}

impl U8x32 {
    /// The highest bit of each byte, from the lowest bit.
    #[inline(always)]
    #[must_use]
    pub fn high_bits(self) -> u32 {
        u32::from_ne_bytes(self.signs().to_ne_bytes())
    }

    /// Pairs of bytes as values of 16 bits, in little-endian order.
    #[inline(always)]
    #[must_use]
    pub fn to_words(self) -> I16x16 {
        I16x16(self.0)
    }
}

instructions! { I16x16:
    to_array(self) -> [i16; 16] { transmute::<__m256i, [i16; 16]>(self.0) }

    /// -1 where the values are equal, and 0 elsewhere.
    equals(self, other: Self) -> Self { I16x16(_mm256_cmpeq_epi16(self.0, other.0)) }

    /// Subtracts the values as unsigned ones.
    saturating_sub_unsigned(self, other: Self) -> Self { I16x16(_mm256_subs_epu16(self.0, other.0)) }

    /// The absolute values. The one of -32768 does not change.
    absolute(self) -> Self { I16x16(_mm256_abs_epi16(self.0)) }

    shift_left<const SHIFT>(self) -> Self { I16x16(_mm256_slli_epi16::<SHIFT>(self.0)) }

    /// `self * other / (1 << 16)`, rounded down.
    times_high(self, other: Self) -> Self { I16x16(_mm256_mulhi_epi16(self.0, other.0)) }

    /// The values 0 to 3, 8 to 11, 4 to 7 and 12 to 15. Doing this twice changes nothing.
    swap_middle(self) -> Self { I16x16(_mm256_permute4x64_epi64::<0b11_01_10_00>(self.0)) }

    /// -1 where the values are larger than those of the other vector, and 0 elsewhere.
    greater(self, other: Self) -> Self { I16x16(_mm256_cmpgt_epi16(self.0, other.0)) }

    /// 0 where all the bits of the other vector are set, and the values where none is.
    unless(self, other: Self) -> Self { I16x16(_mm256_andnot_si256(other.0, self.0)) }

    /// The lower 16 bits of `self * other`.
    times_low(self, other: Self) -> Self { I16x16(_mm256_mullo_epi16(self.0, other.0)) }

    /// Shifts the values as unsigned ones.
    shift_right_unsigned<const SHIFT>(self) -> Self { I16x16(_mm256_srli_epi16::<SHIFT>(self.0)) }

    /// Interleaves the first four values of each half.
    unpack_low(self, other: Self) -> Self { I16x16(_mm256_unpacklo_epi16(self.0, other.0)) }

    /// Interleaves the last four values of each half.
    unpack_high(self, other: Self) -> Self { I16x16(_mm256_unpackhi_epi16(self.0, other.0)) }

    /// Interleaves the first two pairs of values of each half.
    unpack_low_pairs(self, other: Self) -> Self { I16x16(_mm256_unpacklo_epi32(self.0, other.0)) }

    /// Interleaves the last two pairs of values of each half.
    unpack_high_pairs(self, other: Self) -> Self { I16x16(_mm256_unpackhi_epi32(self.0, other.0)) }

    /// Another vector, with 0 in all the lanes.
    zeros(self) -> Self { I16x16(_mm256_setzero_si256()) }

    /// Another vector, with the same two values in all the lanes.
    filled_with_pairs(self, pair: i32) -> Self { I16x16(_mm256_set1_epi32(pair)) }

    /// The opposites of the values where the other vector is negative, and 0 where it is 0.
    with_sign_of(self, other: Self) -> Self { I16x16(_mm256_sign_epi16(self.0, other.0)) }

    /// Limits the values to signed bytes, in the order of [`narrow`](Self::narrow).
    narrow_signed(self, last: Self) -> U8x32 { U8x32(_mm256_packs_epi16(self.0, last.0)) }

    /// The even values of this vector, and the odd ones of the other.
    alternate(self, other: Self) -> Self { I16x16(_mm256_blend_epi16::<0b1010_1010>(self.0, other.0)) }

    /// Moves each even value to the next place, and leaves 0.
    even_to_odd(self) -> Self { I16x16(_mm256_slli_epi32::<16>(self.0)) }

    /// Moves each odd value to the previous place, and leaves 0.
    odd_to_even(self) -> Self { I16x16(_mm256_srli_epi32::<16>(self.0)) }

    /// The last half, then the first half of the other vector.
    last_and_first(self, other: Self) -> Self { I16x16(_mm256_permute2x128_si256::<0x21>(self.0, other.0)) }

    /// The first halves of both vectors.
    first_halves(self, other: Self) -> Self { I16x16(_mm256_permute2x128_si256::<0x20>(self.0, other.0)) }

    /// The last halves of both vectors.
    last_halves(self, other: Self) -> Self { I16x16(_mm256_permute2x128_si256::<0x31>(self.0, other.0)) }
}

instructions! { U8x16:
    /// Limits eight values from each vector to bytes.
    narrow_eights(self, last: Self) -> Self { U8x16(_mm_packus_epi16(self.0, last.0)) }
}

impl I16x16 {
    /// The sums of the pairs of values, with the first one multiplied by `even` and the other one by `odd`.
    #[inline(always)]
    #[must_use]
    pub fn weigh_pairs(self, even: i16, odd: i16) -> I32x8 {
        let ([a, b], [c, d]) = (even.to_le_bytes(), odd.to_le_bytes());
        self.dot(self.filled_with_pairs(i32::from_le_bytes([a, b, c, d])))
    }

    /// `self * other`, in the same order.
    #[inline(always)]
    #[must_use]
    pub fn multiply_wide(self, other: Self) -> [I32x8; 2] {
        let (low, high) = (self.times_low(other), self.times_high(other));
        let (first, last) = (low.unpack_low(high), low.unpack_high(high));
        [first.first_halves(last), first.last_halves(last)].map(|products| I32x8(products.0))
    }

    /// Limits the values to bytes, in the same order.
    #[inline(always)]
    #[must_use]
    pub fn narrow_all(self) -> U8x16 {
        let bytes = self.to_bytes();
        bytes.first_half().narrow_eights(bytes.last_half())
    }
}

impl I32x8 {
    /// `self / (1 << SHIFT)`, rounded.
    #[inline(always)]
    #[must_use]
    pub fn round<const SHIFT: i32>(self) -> Self {
        self.plus(self.filled_with(1 << (SHIFT - 1))).shift_right::<SHIFT>()
    }

    /// Adds the neighbors of each pair, as unsigned values.
    #[inline(always)]
    #[must_use]
    pub fn add_pairs(self) -> U64x4 {
        self.even(self.filled_with(0)).plus(self.odd())
    }

    /// The sum of the values, which wraps around.
    #[inline(always)]
    #[must_use]
    pub fn total(self) -> i32 {
        self.to_array().into_iter().fold(0, i32::wrapping_add)
    }
}

/// Operators, which wrap around.
macro_rules! operators {
    ($($type:ident: $trait:ident::$operator:ident = $function:ident)*) => {
        $(
            impl $trait for $type {
                type Output = Self;

                #[inline(always)]
                fn $operator(self, other: Self) -> Self {
                    self.$function(other)
                }
            }
        )*
    };
}

operators! {
    U8x32: Add::add = plus
    U8x32: Sub::sub = minus
    U8x32: BitAnd::bitand = both
    U8x32: BitOr::bitor = either
    U8x32: BitXor::bitxor = differing
    I16x16: Add::add = plus
    I16x16: Sub::sub = minus
    I32x8: Add::add = plus
}

#[cfg(all(test, target_arch = "x86_64", feature = "detect"))]
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::cast_sign_loss)]
mod tests {
    use std::ops::Range;

    use super::*;

    /// Values that reach the limits of the operations, and noise.
    fn vectors() -> Vec<[u8; 32]> {
        const SPECIAL: [u8; 8] = [0, 1, 2, 127, 128, 129, 254, 255];
        let mut state = 1u32;
        let mut noise = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state >> 24
        };
        let mut vectors = vec![[0; 32], [255; 32], [128; 32], [127; 32]];
        for i in 0..60 {
            vectors.push(std::array::from_fn(|_| match i % 2 {
                0 => noise() as u8,
                _ => SPECIAL[noise() as usize % SPECIAL.len()],
            }));
        }
        vectors
    }

    fn part<const N: usize>(bytes: &[u8; 32], start: usize) -> &[u8; N] {
        bytes[start..][..N].try_into().expect("the length is `N`")
    }

    fn words(bytes: [u8; 32]) -> [i16; 16] {
        std::array::from_fn(|i| i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]))
    }

    fn bytes(words: [i16; 16]) -> [u8; 32] {
        std::array::from_fn(|i| words[i / 2].to_le_bytes()[i % 2])
    }

    fn array(vector: I16x16) -> [i16; 16] {
        words(vector.to_bytes().to_array())
    }

    fn signed(byte: u8) -> i8 {
        i8::from_le_bytes([byte])
    }

    fn unsigned(byte: i8) -> u8 {
        byte.to_le_bytes()[0]
    }

    /// Calls a function with the vectors of all the pairs, inside and outside of [`Avx2::run`].
    fn for_each_pair(test: impl Fn(Avx2, [u8; 32], [u8; 32])) {
        struct Inside<F>(F);
        impl<F: Fn(Avx2)> Work for Inside<F> {
            type Output = ();

            #[inline(always)]
            fn run(self, avx2: Avx2) {
                (self.0)(avx2);
            }
        }
        // There is nothing to test on other processors.
        let Some(avx2) = Avx2::detect() else { return };
        let vectors = vectors();
        for &a in &vectors {
            for &b in &vectors {
                test(avx2, a, b);
                avx2.run(Inside(|avx2| test(avx2, a, b)));
            }
        }
    }

    #[test]
    fn values_are_quantized_like_one_by_one() {
        for_each_pair(|avx2, a, b| {
            let (a, b) = (words(a), words(b));
            let (x, y) = (avx2.from_i16(a), avx2.from_i16(b));
            let each = |value: fn(i16, i16) -> i16| std::array::from_fn::<_, 16, _>(|i| value(a[i], b[i]));
            let pair = |i: usize| i32::from(a[2 * i]) * 7 - i32::from(a[2 * i + 1]) * 9;
            assert_eq!(x.weigh_pairs(7, -9).to_array(), std::array::from_fn(pair));
            assert_eq!(
                x.weigh_pairs(7, -9).round::<3>().to_array(),
                std::array::from_fn(|i| (pair(i) + 4) >> 3)
            );
            assert_eq!(array(x.greater(y)), each(|a, b| -i16::from(a > b)));
            assert_eq!(array(x.unless(y)), each(|a, b| a & !b));
            assert_eq!(array(x.times_low(y)), each(i16::wrapping_mul));
            assert_eq!(array(x.shift_right_unsigned::<15>()), each(|a, _| i16::from(a < 0)));

            let products = x.multiply_wide(y).map(I32x8::to_array);
            let product = |i: usize| i32::from(a[i]) * i32::from(b[i]);
            assert_eq!(products.concat(), (0..16).map(product).collect::<Vec<_>>());
            let [first, last] = x.multiply_wide(y);
            let differences = std::array::from_fn(|i| product(i).wrapping_sub(product(i + 8)));
            assert_eq!(first.minus(last).to_array(), differences);
            assert_eq!(
                first.shift_right::<31>().to_array(),
                std::array::from_fn(|i| product(i) >> 31)
            );

            assert_eq!(avx2.from_i32(first.to_array()).to_array(), first.to_array());
            let limited = |i| product(i).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
            assert_eq!(array(first.narrow(last).swap_middle()), std::array::from_fn(limited));
            let unsigned = |i: usize| u64::from(u32::from_ne_bytes(product(i).to_ne_bytes()));
            let sums = std::array::from_fn(|i| unsigned(2 * i) + unsigned(2 * i + 1));
            assert_eq!(avx2.zeros_u64().plus(first.add_pairs()).to_array(), sums);
        });
    }

    #[test]
    fn vectors_are_made_of_their_lanes() {
        for_each_pair(|avx2, a, b| {
            let (first, last) = (part(&a, 0), part(&b, 16));
            let halves: [u8; 32] = std::array::from_fn(|i| if i < 16 { a[i] } else { b[i] });
            assert_eq!(avx2.load(&a).to_array(), a);
            assert_eq!(avx2.load_halves(first, last).to_array(), halves);
            let quarters = std::array::from_fn(|i| u64::from_le_bytes(*part(&a, 8 * i)));
            assert_eq!(avx2.from_u64(quarters).to_array(), a);
            let eighths = std::array::from_fn(|i| u32::from_le_bytes(*part(&a, 4 * i)));
            assert_eq!(avx2.from_u32(eighths).to_array(), a);
            assert_eq!(avx2.splat(a[0]).to_array(), [a[0]; 32]);
            let spread = avx2.spread([a[0], a[1], a[2], a[3]]);
            assert_eq!(spread.to_array(), std::array::from_fn(|i| a[i / 8]));
            assert_eq!(array(avx2.splat_i16(words(a)[0])), [words(a)[0]; 16]);
            assert_eq!(avx2.zeros_i32().to_array(), [0; 8]);
            assert_eq!(avx2.load(&a).is_zero(), a == [0; 32]);
        });
    }

    #[test]
    fn bytes_are_like_scalars() {
        for_each_pair(|avx2, a, b| {
            let (x, y) = (avx2.load(&a), avx2.load(&b));
            let check = |result: U8x32, lane: &dyn Fn(u8, u8) -> u8| {
                assert_eq!(
                    result.to_array(),
                    std::array::from_fn(|i| lane(a[i], b[i])),
                    "{a:?} {b:?}"
                );
            };
            check(x.min(y), &|a, b| a.min(b));
            check(x.max(y), &|a, b| a.max(b));
            check(x.saturating_add(y), &u8::saturating_add);
            check(x.saturating_sub(y), &u8::saturating_sub);
            check(x.saturating_add_signed(y), &|a, b| {
                unsigned(signed(a).saturating_add(signed(b)))
            });
            check(x.saturating_sub_signed(y), &|a, b| {
                unsigned(signed(a).saturating_sub(signed(b)))
            });
            check(x.equals(y), &|a, b| if a == b { 255 } else { 0 });
            check(x.average(y), &|a, b| (u16::from(a) + u16::from(b)).div_ceil(2) as u8);
            check(x + y, &u8::wrapping_add);
            check(x - y, &u8::wrapping_sub);
            check(x & y, &|a, b| a & b);
            check(x | y, &|a, b| a | b);
            check(x ^ y, &|a, b| a ^ b);

            let sums = x.absolute_differences(y).to_array();
            let expected = std::array::from_fn(|i| {
                let lanes = 4 * i..4 * i + 8;
                let sum = |lanes: Range<usize>| lanes.map(|i| i32::from(a[i].abs_diff(b[i]))).sum();
                if i % 2 == 0 {
                    sum(lanes)
                } else {
                    0
                }
            });
            assert_eq!(sums, expected);
        });
    }

    #[test]
    fn bytes_go_to_their_positions() {
        for_each_pair(|avx2, a, b| {
            let (x, y) = (avx2.load(&a), avx2.load(&b));
            // The position of a lane in its half, and that of the half.
            let check = |result: U8x32, lane: &dyn Fn(usize, usize) -> u8| {
                assert_eq!(result.to_array(), std::array::from_fn(|i| lane(i % 16, i / 16 * 16)));
            };
            let either = |i: usize, position: usize| if i % 2 == 0 { a[position] } else { b[position] };
            check(x.unpack_low(y), &|i, half| either(i, half + i / 2));
            check(x.unpack_high(y), &|i, half| either(i, half + 8 + i / 2));
            let positions = y & avx2.splat(15);
            check(x.shuffle(positions), &|i, half| a[half + usize::from(b[half + i] % 16)]);
            check(x.first_quarters(y), &|i, half| {
                if i < 8 {
                    a[half + i]
                } else {
                    b[half + i - 8]
                }
            });
            check(x.last_quarters(y), &|i, half| {
                if i < 8 {
                    a[half + i + 8]
                } else {
                    b[half + i]
                }
            });
            check(x.from_byte::<5>(y), &|i, half| {
                if i < 11 {
                    a[half + i + 5]
                } else {
                    b[half + i - 11]
                }
            });
            check(x.last_and_first(y), &|i, half| if half == 0 { a[16 + i] } else { b[i] });
            let [first, last] = x.widen().map(array);
            for i in 0..16 {
                let start = i / 8 * 16 + i % 8;
                assert_eq!([first[i], last[i]], [a[start], a[start + 8]].map(i16::from));
            }
        });
    }

    #[test]
    fn words_are_like_scalars() {
        for_each_pair(|avx2, a, b| {
            let (x, y) = (avx2.load(&a), avx2.load(&b));
            let shifted = x.shift_pairs_right::<3>().to_array();
            assert_eq!(shifted, bytes(words(a).map(|word| ((word as u16) >> 3) as i16)));
            let product = |i: usize| i32::from(a[i]) * i32::from(signed(b[i]));
            let limited = |value: i32| value.clamp(-0x8000, 0x7FFF) as i16;
            assert_eq!(
                array(x.dot(y)),
                std::array::from_fn(|i| limited(product(2 * i) + product(2 * i + 1)))
            );

            // Any bytes are values of 16 bits.
            let [x, y] = [a, b].map(|bytes| words_of(avx2, bytes));
            let (a, b) = (words(a), words(b));
            let check = |result: I16x16, lane: &dyn Fn(i16, i16) -> i16| {
                assert_eq!(array(result), std::array::from_fn(|i| lane(a[i], b[i])), "{a:?} {b:?}");
            };
            check(x, &|a, _| a);
            check(x.shift_right::<7>(), &|a, _| a >> 7);
            check(x.saturating_add(y), &i16::saturating_add);
            check(x.min(y), &|a, b| a.min(b));
            check(x.max(y), &|a, b| a.max(b));
            check(x.multiply_high(y), &|a, b| {
                (((i32::from(a) * i32::from(b)) + 0x4000) >> 15) as i16
            });
            let quarter = |i: usize, from: usize| {
                if i % 8 < 4 {
                    a[i / 8 * 8 + from + i % 4]
                } else {
                    b[i / 8 * 8 + from + i % 4]
                }
            };
            assert_eq!(array(x.first_quarters(y)), std::array::from_fn(|i| quarter(i, 0)));
            assert_eq!(array(x.last_quarters(y)), std::array::from_fn(|i| quarter(i, 4)));
            check(x + y, &i16::wrapping_add);
            check(x - y, &i16::wrapping_sub);
            let narrow = std::array::from_fn(|i| {
                let from = if i % 16 < 8 { a } else { b };
                from[i / 16 * 8 + i % 8].clamp(0, 255) as u8
            });
            assert_eq!(x.narrow(y).to_array(), narrow);

            let product = |i: usize| i32::from(a[i]) * i32::from(b[i]);
            let sums: [i32; 8] = std::array::from_fn(|i| product(2 * i).wrapping_add(product(2 * i + 1)));
            assert_eq!(x.dot(y).to_array(), sums);
            let sum = x.dot(y) + x.dot(y);
            assert_eq!(sum.to_array(), sums.map(|sum| sum.wrapping_mul(2)));
        });
    }

    #[test]
    fn halves_are_like_vectors() {
        for_each_pair(|avx2, a, b| {
            let (first, last): (&[u8; 16], &[u8; 16]) = (part(&a, 0), part(&b, 16));
            let (x, y) = (avx2.load_16(first), avx2.load_16(last));
            assert_eq!(x.to_array(), *first);
            assert_eq!(x.widen().to_array(), first.map(i16::from));
            assert_eq!(x.widen().narrow_all().to_array(), *first);
            assert_eq!(x.twice().to_array(), std::array::from_fn(|i| first[i % 16]));
            let average = |i: usize| ((u16::from(first[i]) + u16::from(last[i]) + 1) >> 1) as u8;
            assert_eq!(x.average(y).to_array(), std::array::from_fn(average));
            assert_eq!(avx2.load(&a).first_half().to_array(), *first);
            assert_eq!(avx2.load(&b).last_half().to_array(), *last);
        });
    }

    #[test]
    fn words_go_to_their_positions() {
        for_each_pair(|avx2, a, b| {
            let (a, b) = (words(a), words(b));
            let (x, y) = (avx2.from_i16(a), avx2.from_i16(b));
            assert_eq!(x.to_array(), a);
            assert_eq!(x.to_bytes().to_words().to_array(), a);
            assert_eq!(x.narrow_all().to_array(), a.map(|word| word.clamp(0, 255) as u8));
            assert_eq!(x.absolute().to_array(), a.map(i16::wrapping_abs));
            assert_eq!(x.shift_left::<3>().to_array(), a.map(|word| word.wrapping_mul(8)));
            let odd_only = |i: usize| if i % 2 == 1 { a[i - 1] } else { 0 };
            assert_eq!(x.even_to_odd().to_array(), std::array::from_fn(odd_only));
            let even_only = |i: usize| if i % 2 == 0 { a[i + 1] } else { 0 };
            assert_eq!(x.odd_to_even().to_array(), std::array::from_fn(even_only));
            let check = |result: I16x16, lane: &dyn Fn(i16, i16) -> i16| {
                assert_eq!(result.to_array(), std::array::from_fn(|i| lane(a[i], b[i])));
            };
            check(x.equals(y), &|a, b| if a == b { -1 } else { 0 });
            check(x.saturating_sub_unsigned(y), &|a, b| {
                (a as u16).saturating_sub(b as u16) as i16
            });
            check(x.with_sign_of(y), &|a, b| a.wrapping_mul(b.signum()));
            check(x.times_high(y), &|a, b| ((i32::from(a) * i32::from(b)) >> 16) as i16);
            let products = a.iter().zip(&b).map(|(&a, &b)| i32::from(a) * i32::from(b));
            assert_eq!(x.dot(y).total(), products.fold(0, i32::wrapping_add));

            let narrow: [u8; 32] = std::array::from_fn(|i| {
                let from = if i / 8 % 2 == 0 { a } else { b };
                from[i / 16 * 8 + i % 8].clamp(-128, 127) as u8
            });
            assert_eq!(x.narrow_signed(y).to_array(), narrow);
            let high_bits = (0..32).fold(0, |bits, i| bits | u32::from(narrow[i] >> 7) << i);
            assert_eq!(x.narrow_signed(y).high_bits(), high_bits);

            // Whether a lane is from the other vector, and its position there. The arguments are its position in its half,
            // and the start of this half.
            let check = |result: I16x16, from: &dyn Fn(usize, usize) -> (bool, usize)| {
                let lane = |i: usize| match from(i % 8, i / 8 * 8) {
                    (false, position) => a[position],
                    (true, position) => b[position],
                };
                assert_eq!(result.to_array(), std::array::from_fn(lane));
            };
            check(x.unpack_low(y), &|i, half| (i % 2 == 1, half + i / 2));
            check(x.unpack_high(y), &|i, half| (i % 2 == 1, half + 4 + i / 2));
            check(x.unpack_low_pairs(y), &|i, half| {
                (i / 2 % 2 == 1, half + i / 4 * 2 + i % 2)
            });
            check(x.unpack_high_pairs(y), &|i, half| {
                (i / 2 % 2 == 1, half + 4 + i / 4 * 2 + i % 2)
            });
            check(x.alternate(y), &|i, half| (i % 2 == 1, half + i));
            check(x.last_and_first(y), &|i, half| (half == 8, 8 - half + i));
            check(x.first_halves(y), &|i, half| (half == 8, i));
            check(x.last_halves(y), &|i, half| (half == 8, 8 + i));
        });
    }

    /// Any values of 16 bits, from the operations that give some.
    fn words_of(avx2: Avx2, bytes: [u8; 32]) -> I16x16 {
        let bytes = avx2.load(&bytes);
        // The low and the high bytes, each in 16 bits.
        let low = bytes & avx2.splat_i16(0xFF).to_bytes();
        let high = bytes.shift_pairs_right::<8>();
        let one = avx2.splat_i16(1).to_bytes();
        let (low, high) = (low.dot(one), high.dot(one));
        let mut high = high;
        for _ in 0..8 {
            high = high + high;
        }
        low + high
    }
}
