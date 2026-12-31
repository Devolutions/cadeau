//! Tests of the encoder on synthetic sequences.
//!
//! The tests of `reference` compare the encoder with the one of an `xmf.dll` that uses libvpx 1.10.0. They are
//! ignored by default, because they need its path in `XMF_REFERENCE_LIBRARY`. Add `-- --include-ignored` to run them.

mod api;
mod conformance;
mod reference;
mod sequence;
mod threads;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, wide as _, xmf_threads as _}; // Used by the library.
