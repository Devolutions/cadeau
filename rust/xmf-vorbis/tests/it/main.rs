//! Tests of the decoder on whole streams.
//!
//! Some tests are ignored because they need files that are not in the repository. A variable gives their path:
//!
//! - `XMF_VORBIS_REFERENCE`: path of a libvorbis 1.3.7 library, built as `PORTING.md` says.
//! - `XMF_VORBIS_FILES`: folder of Ogg Vorbis files, such as those of `https://fate-suite.ffmpeg.org/vorbis/`.
//!
//! Prefer `cargo test --release` for them.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    clippy::incompatible_msrv, // Only the library must work with old compilers.
    clippy::print_stdout
)]

mod decoder;
mod decoder_reference;
mod media;
mod random;
mod reference;

use {bytemuck as _, wide as _}; // Used by the library.
