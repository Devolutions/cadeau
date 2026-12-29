//! Writes that do not go through the caches of the processor, for large images.
//!
//! For an ordinary write, the processor first reads the memory that it is about to replace. x86 processors have
//! instructions, called non-temporal, that write whole vectors without this. They only help for images that do not fit in
//! the caches, because the memory is slower, and because the pixels are not in the caches for whoever reads them next.

use core::mem::size_of;

use bytemuck::Pod;
use xpp_ffi_rows::Rows;

use self::stream::Stream;

/// How rows are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writes {
    Ordinary,
    /// Only for rows that overlap nothing. The same as `Ordinary` on processors other than x86.
    Uncached,
}

/// Writes rows of `N` planes, for one thread.
pub(crate) struct Writer<T, const N: usize> {
    planes: [Rows<T>; N],
    uncached: Option<(Stream, [Buffer<T>; N])>,
}

impl<T: Pod + Default, const N: usize> Writer<T, N> {
    pub(crate) fn new(planes: [Rows<T>; N], writes: Writes) -> Self {
        let is_uncached = writes == Writes::Uncached && Stream::IS_USEFUL;
        let uncached = is_uncached.then(|| (Stream::new(), planes.map(|plane| Buffer::new(plane.row_len()))));
        Self { planes, uncached }
    }

    /// Calls `make` with row `y` of each plane, or with a buffer that is then copied to it.
    ///
    /// # Safety
    ///
    /// Same as [`Rows::write_rows`]. Besides, nothing may use the row before this writer is dropped.
    pub(crate) unsafe fn write<R>(&mut self, y: usize, make: impl FnOnce([&mut [T]; N]) -> R) -> R {
        let Some((stream, buffers)) = &mut self.uncached else {
            // SAFETY: Same contract.
            return unsafe { Rows::write_rows(self.planes, y, make) };
        };

        let mut targets = self.planes.iter().zip(buffers.iter_mut());
        let mut next_row = || targets.next().map(|(plane, buffer)| buffer.row_for(plane.address(y)));
        let result = make(self.planes.map(|_| next_row().unwrap_or_default()));

        for (plane, buffer) in self.planes.iter().zip(buffers) {
            // SAFETY: Same contract.
            let row = unsafe { plane.row_mut(y) };
            let pixels = buffer.row_for(row.as_mut_ptr());
            // SAFETY: Same contract.
            unsafe { stream.copy(bytemuck::cast_slice(pixels), bytemuck::cast_slice_mut(row)) };
        }
        result
    }
}

/// Room for a row, in the caches.
struct Buffer<T> {
    values: Vec<T>,
    row_len: usize,
}

impl<T: Pod + Default> Buffer<T> {
    /// When a read has the same place in a page as a recent write, the processor waits for this write.
    const PAGE: usize = 4096;

    fn new(row_len: usize) -> Self {
        let values = vec![T::default(); row_len + Self::PAGE / size_of::<T>()];
        Self { values, row_len }
    }

    /// Returns the part of the buffer that has the same place in a page as the row at this address.
    ///
    /// The copy then always reads ahead of the places that it writes. Otherwise it can take several times as long.
    fn row_for(&mut self, address: *mut T) -> &mut [T] {
        let distance = (address as usize).wrapping_sub(self.values.as_ptr() as usize) % Self::PAGE;
        let start = distance / size_of::<T>();
        &mut self.values[start..start + self.row_len]
    }
}

#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "sse2"))]
mod stream {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::{__m128i, _mm_loadu_si128, _mm_sfence, _mm_stream_si128};
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_sfence, _mm_stream_si128};
    use core::mem::size_of;

    /// Size of a vector, and what its address must be a multiple of.
    const VECTOR: usize = size_of::<__m128i>();

    /// Copies without going through the caches. This can take effect late, but not after this is dropped.
    pub(super) struct Stream(());

    impl Stream {
        pub(super) const IS_USEFUL: bool = true;

        pub(super) fn new() -> Self {
            Self(())
        }

        /// Copies bytes to a slice of the same length.
        ///
        /// # Safety
        ///
        /// Nothing may use the bytes of `to` before this is dropped, except to write them again with it.
        #[allow(clippy::unused_self)] // So that no copy is made without the fence.
        pub(super) unsafe fn copy(&mut self, from: &[u8], to: &mut [u8]) {
            let start = to.as_ptr().align_offset(VECTOR).min(to.len());
            let (from_start, from) = from.split_at(start);
            let (to_start, to) = to.split_at_mut(start);
            to_start.copy_from_slice(from_start);

            let mut from = from.chunks_exact(VECTOR);
            let mut to = to.chunks_exact_mut(VECTOR);
            for (from, to) in from.by_ref().zip(to.by_ref()) {
                // SAFETY: The slice has the size of a vector, whose address can be any.
                let vector = unsafe { _mm_loadu_si128(from.as_ptr().cast()) };
                // SAFETY: The slice has the size of a vector, and `align_offset` made its address a multiple of 16. The
                // caller guarantees that nothing uses these bytes before the fence.
                unsafe { _mm_stream_si128(to.as_mut_ptr().cast(), vector) };
            }
            to.into_remainder().copy_from_slice(from.remainder());
        }
    }

    impl Drop for Stream {
        /// Makes what this thread wrote visible, before it tells the others that it is done.
        fn drop(&mut self) {
            // SAFETY: All processors with SSE2 have this instruction, which has no other condition.
            unsafe { _mm_sfence() };
        }
    }
}

#[cfg(not(all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "sse2")))]
mod stream {
    /// An ordinary copy, never used.
    pub(super) struct Stream;

    impl Stream {
        pub(super) const IS_USEFUL: bool = false;

        pub(super) fn new() -> Self {
            Self
        }

        /// # Safety
        ///
        /// None here, but the other version has a condition.
        #[allow(clippy::unused_self)]
        pub(super) unsafe fn copy(&mut self, from: &[u8], to: &mut [u8]) {
            to.copy_from_slice(from);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes rows of noise at all alignments, and checks all the memory around them.
    #[test]
    fn rows_are_the_same_at_any_address() {
        for (row_len, step) in [(1, 1), (15, 17), (16, 16), (33, 64), (100, 101), (5000, 5003)] {
            for start in 0..33 {
                let height = 3;
                let value = |y: usize, x: usize| u8::try_from((y * 31 + x * 7) % 251).expect("below 256");
                let mut memory = vec![255; start + step * height + 40];
                let mut expected = memory.clone();
                for y in 0..height {
                    for x in 0..row_len {
                        expected[start + y * step + x] = value(y, x);
                    }
                }

                let step = i32::try_from(step).expect("small");
                let rows = Rows::new(memory[start..].as_mut_ptr(), step, row_len, height).expect("valid");
                let mut writer = Writer::new([rows], Writes::Uncached);
                for y in 0..height {
                    let make = |[row]: [&mut [u8]; 1]| {
                        assert_eq!(row.len(), row_len);
                        row.iter_mut().enumerate().for_each(|(x, byte)| *byte = value(y, x));
                    };
                    // SAFETY: The rows are inside of the memory, which nothing else uses.
                    unsafe { writer.write(y, make) };
                }
                drop(writer);
                assert!(memory == expected, "length {row_len} at {start}");
            }
        }
    }
}
