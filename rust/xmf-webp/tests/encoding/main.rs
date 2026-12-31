//! Tests of the encoder.
//!
//! The tests of `reference` compare the encoder with libwebp. They are ignored by default, for the same reason as those
//! of the decoder.

#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]

mod lossless;
mod lossy;
mod pictures;
mod reference;
#[path = "../support/mod.rs"]
mod support;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, md5 as _, wide as _, xmf_vp8 as _}; // Used by the library and by other tests.
