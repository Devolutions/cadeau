//! Tests of the decoder on whole files.
//!
//! The tests of `reference` compare the decoder with libwebp. They are ignored by default, because they need the path of
//! `libwebp.dll` in `WEBP_REFERENCE_LIBRARY`, and the one of a directory of WebP files in `WEBP_TEST_FILES`, such as
//! those of <https://chromium.googlesource.com/webm/libwebp-test-data>. Add `-- --include-ignored` to run them.

mod files;
mod media;
mod reference;
#[path = "../support/mod.rs"]
mod support;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, wide as _, xmf_vp8 as _}; // Used by the library.
