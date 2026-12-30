//! VP9 bitstream decoding, one frame at a time.
//!
//! Derived from `filmcraft-vp9` 0.9.0 and `filmcraft-bitstream` 0.9.0 (MIT OR Apache-2.0). See `NOTICE.md` for the
//! list of changes, and for the files that follow libvpx instead. Section numbers refer to the VP9 Bitstream &
//! Decoding Process Specification, version 0.6.

mod bit_reader;
pub(crate) mod boolcoder;
pub(crate) mod decoder;
pub(crate) mod edge_filter;
mod edge_filter8;
pub(crate) mod frame;
mod header;
mod inter;
pub(crate) mod interpolate;
pub(crate) mod interpolate8;
mod interpolate_avx2;
pub(crate) mod intra;
pub(crate) mod loopfilter;
pub(crate) mod post;
pub(crate) mod probs;
pub(crate) mod sample;
#[rustfmt::skip]
#[allow(dead_code)] // The tables are kept whole, as in the specification.
pub(crate) mod spec_tables;
pub(crate) mod tables;
mod tile;
pub(crate) mod transform;
pub(crate) mod transform8;
#[rustfmt::skip]
#[allow(dead_code, clippy::all)] // Generated code.
mod transform_gen;
pub(crate) mod workers;

/// The first `N` elements of `s`, or `None` when it is shorter.
#[inline]
fn first_n<T, const N: usize>(s: &[T]) -> Option<&[T; N]> {
    s.get(..N).and_then(|s| s.try_into().ok())
}

/// Mutable version of [`first_n`].
#[inline]
fn first_n_mut<T, const N: usize>(s: &mut [T]) -> Option<&mut [T; N]> {
    s.get_mut(..N).and_then(|s| s.try_into().ok())
}
