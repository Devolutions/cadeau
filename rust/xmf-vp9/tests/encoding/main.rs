//! Tests of the encoder on a made-up recording.
//!
//! The tests of `reference` compare the encoder with the one of an `xmf.dll` that uses libvpx 1.10.0. They are ignored
//! because they need its path, in `XMF_REFERENCE_LIBRARY`.

mod api;
mod picture;
mod reference;
#[allow(clippy::cast_possible_truncation, unreachable_pub)] // Shared with the unit tests.
#[path = "../../src/encoder/scene.rs"]
mod scene;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, md5 as _, wide as _, xmf_threads as _, xmf_vp9_avx2 as _}; // Used by the library and by the tests of the decoder.
