//! Tests of the encoder and the decoder on whole streams.
//!
//! Some tests are ignored because they need files that are not in the repository. A variable gives their path:
//!
//! - `XMF_OPUS_VECTORS`: folder of the official test vectors, `opus_testvectors-rfc8251.tar.gz` of
//!   `https://opus-codec.org/testvectors/`.
//! - `XMF_OPUS_REFERENCE`: path of a libopus 1.6.1 library, built as `PORTING.md` says.
//!
//! Prefer `cargo test --release` for them.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::print_stdout,
    clippy::similar_names // encoder and decoder
)]

mod decoder;
mod decoder_conformance;
mod decoder_reference;
mod encoder;
mod encoder_reference;
mod media;
mod reference;
mod webm;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, wide as _}; // Used by the library.
