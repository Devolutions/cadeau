//! AV1 video decoder and encoder, written from the AV1 specification.
#![forbid(unsafe_code)]
// The items are public inside of the crate. Only what this file exports is public.
#![allow(unreachable_pub)]
// A codec converts integers all the time, and its inner functions have to be inlined to use vectors.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::inline_always,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::useless_let_if_seq
)]
// `clippy.toml` has the Rust version of the other crates: this one asks for a newer one.
#![allow(clippy::incompatible_msrv)]
#![cfg_attr(test, allow(clippy::unwrap_used))]
#![allow(dead_code, unused_imports)] // Until the decoder uses everything.

mod bits;
mod block;
mod decoder;
mod encoder;
mod entropy;
mod error;
mod filter;
mod frame;
mod header;
mod obu;
mod picture;
mod predict;
mod recon;
mod sample;
mod tables;
mod threads;
mod transform;
mod types;

pub use decoder::{Decoder, DecoderConfig};
pub use error::DecodeError;
pub use frame::{ChromaFormat, Frame, PlaneView};
