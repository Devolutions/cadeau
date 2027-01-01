//! Tests of the decoder on whole streams.
//!
//! Some tests need files that are not in the repository, and do nothing without them. Variables give their paths:
//!
//! - `OPENH264_STREAMS`: the folder `res` of openh264 v2.7.0. Prefer `cargo test --release` for it.
//! - `OPENH264_REFERENCE_LIBRARY`: a library with the functions listed in `reference.rs`, on top of openh264 v2.7.0.

mod conformance;
mod damaged;
#[cfg(feature = "chroma-formats")]
mod formats;
mod frames;
mod media;
mod reference;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, wide as _, xmf_mp4 as _, xmf_threads as _, xmf_vp9_avx2 as _}; // Used by the library and by other tests.
