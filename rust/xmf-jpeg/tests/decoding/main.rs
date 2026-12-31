//! Tests of the decoder on whole files.
//!
//! The tests of `reference` compare the decoder with libjpeg-turbo. They are ignored by default, because they need the
//! path of `turbojpeg.dll` in `JPEG_REFERENCE_LIBRARY`, and the one of a directory of JPEG files in `JPEG_TEST_FILES`.
//! Add `-- --include-ignored` to run them.

mod files;
mod media;
mod reference;
#[path = "../support/mod.rs"]
mod support;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, wide as _}; // Used by the library.
