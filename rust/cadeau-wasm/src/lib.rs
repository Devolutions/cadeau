//! Records and plays WebM in a browser, and compares and converts pictures.
//!
//! The JavaScript interface is in `bindings.rs`, which only exists on WebAssembly. It is a thin layer over
//! [`WebmEncoder`], [`WebmDecoder`] and [`pixels`], which work on all platforms, so that native tests and measurements
//! use the same code as a page. See `README.md`.

#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(unsafe_code)] // `wasm-bindgen` generates some, and allows it.

#[cfg(target_arch = "wasm32")]
#[allow(unreachable_pub, clippy::incompatible_msrv)] // JavaScript uses them.
mod bindings;
#[cfg(any(feature = "measure", not(target_arch = "wasm32")))]
pub mod checks;
mod decoder;
mod encoder;
mod error;
#[cfg(any(feature = "measure", not(target_arch = "wasm32")))]
pub mod pictures;
pub mod pixels;
#[cfg(any(feature = "measure", not(target_arch = "wasm32")))]
pub mod speed;

pub use decoder::{Picture, WebmDecoder};
pub use encoder::{default_bitrate, Codec, EncoderOptions, Transparency, WebmEncoder};
pub use error::Error;
