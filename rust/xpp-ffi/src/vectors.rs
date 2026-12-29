//! Vectors of 16 or 32 bytes, for the loops that gain from the second kind.
//!
//! The library must run on processors that only have the first kind, so this is chosen at run time. The functions of a
//! [`Vector`] only become single instructions in a function that has the same instructions enabled. So everything between
//! them must be inlined, and no closure can have a vector.

#[cfg(target_arch = "x86_64")]
use core::sync::atomic::{AtomicU8, Ordering};

use bytemuck::cast;
use wide::u8x16;

/// The instructions that this processor has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Instructions {
    /// Those that the whole program needs.
    Common,
    #[cfg(target_arch = "x86_64")]
    Avx2(Detected),
}

/// Only made on a processor that has the instructions.
#[cfg(target_arch = "x86_64")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Detected(());

impl Instructions {
    #[inline]
    pub(crate) fn detect() -> Self {
        #[cfg(target_arch = "x86_64")]
        if has_avx2() {
            return Self::Avx2(Detected(()));
        }
        Self::Common
    }
}

/// Asks the processor once, then remembers the answer.
///
/// The macro does this too, but the compiler does not know that it cannot panic.
#[cfg(target_arch = "x86_64")]
#[inline]
fn has_avx2() -> bool {
    const UNKNOWN: u8 = 0;
    const NO: u8 = 1;
    const YES: u8 = 2;
    static ANSWER: AtomicU8 = AtomicU8::new(UNKNOWN);

    #[cold]
    #[inline(never)]
    extern "C" fn ask() -> u8 {
        let answer = if std::is_x86_feature_detected!("avx2") { YES } else { NO };
        ANSWER.store(answer, Ordering::Relaxed);
        answer
    }

    let mut answer = ANSWER.load(Ordering::Relaxed);
    if answer == UNKNOWN {
        answer = ask();
    }
    answer == YES
}

/// Some bytes that are used at once.
///
/// # Safety
///
/// The functions of a type can only be called on a processor that has its instructions.
pub(crate) unsafe trait Vector: Copy {
    /// Size in bytes.
    const LEN: usize;

    /// Returns bytes that are all 0.
    unsafe fn zero() -> Self;

    /// Reads [`Self::LEN`] bytes, which must be readable. The address can be any.
    unsafe fn load(from: *const u8) -> Self;

    /// Writes [`Self::LEN`] bytes, which must be writable. The address can be any.
    unsafe fn store(self, to: *mut u8);

    /// Adds the bits that differ between two others.
    unsafe fn add_difference(self, first: Self, second: Self) -> Self;

    /// Tells whether a bit is 1.
    unsafe fn has_bits(self) -> bool;
}

// SAFETY: The whole program has these instructions.
unsafe impl Vector for u8x16 {
    const LEN: usize = 16;

    #[inline]
    unsafe fn zero() -> Self {
        Self::ZERO
    }

    #[inline]
    unsafe fn load(from: *const u8) -> Self {
        // SAFETY: Same contract. An array of bytes has no alignment.
        cast(unsafe { from.cast::<[u8; 16]>().read() })
    }

    #[inline]
    unsafe fn store(self, to: *mut u8) {
        // SAFETY: Same contract. An array of bytes has no alignment.
        unsafe { to.cast::<[u8; 16]>().write(cast(self)) };
    }

    #[inline]
    unsafe fn add_difference(self, first: Self, second: Self) -> Self {
        self | (first ^ second)
    }

    #[inline]
    unsafe fn has_bits(self) -> bool {
        self != Self::ZERO
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) use avx2::Bytes32;

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use core::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_or_si256, _mm256_setzero_si256, _mm256_storeu_si256, _mm256_testz_si256,
        _mm256_xor_si256,
    };

    use super::Vector;

    /// 32 bytes, for processors with AVX2.
    #[derive(Clone, Copy)]
    pub(crate) struct Bytes32(__m256i);

    // SAFETY: These functions have the same condition as the instructions.
    unsafe impl Vector for Bytes32 {
        const LEN: usize = 32;

        #[inline]
        unsafe fn zero() -> Self {
            // SAFETY: The processor has this instruction.
            Self(unsafe { _mm256_setzero_si256() })
        }

        #[inline]
        unsafe fn load(from: *const u8) -> Self {
            // SAFETY: Same contract.
            Self(unsafe { _mm256_loadu_si256(from.cast()) })
        }

        #[inline]
        unsafe fn store(self, to: *mut u8) {
            // SAFETY: Same contract.
            unsafe { _mm256_storeu_si256(to.cast(), self.0) };
        }

        #[inline]
        unsafe fn add_difference(self, first: Self, second: Self) -> Self {
            // SAFETY: The processor has this instruction.
            let difference = unsafe { _mm256_xor_si256(first.0, second.0) };
            // SAFETY: The processor has this instruction.
            Self(unsafe { _mm256_or_si256(self.0, difference) })
        }

        #[inline]
        unsafe fn has_bits(self) -> bool {
            // SAFETY: The processor has this instruction.
            unsafe { _mm256_testz_si256(self.0, self.0) == 0 }
        }
    }
}
