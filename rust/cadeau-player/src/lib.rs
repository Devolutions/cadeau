//! Reads the events, the tags and the chapters of a recording in a web page.
//!
//! The page plays the video itself. This part finds what the browser does not show, in a file that it gets piece by piece. The
//! JavaScript interface is in `bindings.rs`, which only exists on WebAssembly. See `README.md`.

#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(unsafe_code)] // `wasm-bindgen` generates some, and allows it.
#![cfg_attr(test, allow(unused_crate_dependencies))] // Some are for the example.

#[cfg(target_arch = "wasm32")]
#[allow(unreachable_pub, clippy::incompatible_msrv)] // JavaScript uses them.
mod bindings;
mod cipher;
mod events;
mod input;

pub use events::{ChapterStart, Details, Error, Event, EventReader, Progress};
pub use input::BLOCK_LEN;
