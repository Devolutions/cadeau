//! Tests of the decoder on whole streams.
//!
//! The tests of `reference` compare the decoder with the one of an `xmf.dll` that uses libvpx 1.10.0. They are
//! ignored by default, because they need its path in `XMF_REFERENCE_LIBRARY`. Add `-- --include-ignored` to run them.

mod conformance;
mod craft;
mod damaged;
mod key_frame;
mod media;
mod reference;
mod threads;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, wide as _, xmf_threads as _}; // Used by the library.
