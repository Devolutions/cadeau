//! Tests of the encoder on synthetic pictures.
//!
//! The tests of `reference` compare the encoder with openh264. They are ignored by default, because they need a library
//! that `OPENH264_REFERENCE_LIBRARY` gives, with the functions listed in `reference.rs`. Add `-- --include-ignored` to
//! run them, with `--release`.

mod api;
mod conformance;
mod images;
mod reference;
mod sequence;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, wide as _, xmf_mp4 as _, xmf_threads as _, xmf_vp9_avx2 as _}; // Used by the library and by other tests.
