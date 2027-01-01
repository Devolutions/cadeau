//! Records, plays and changes recordings in a browser, and compares and converts pictures.
//!
//! The JavaScript interface is in `bindings`, which only exists on WebAssembly. It is a thin layer over the other crates and what is
//! here, such as [`WebmEncoder`], [`WebmDecoder`] and [`pixels`], which work on all platforms, so that native tests and measurements
//! use the same code as a page. See `README.md`.

#![forbid(unsafe_op_in_unsafe_fn)]
// The bindings and the examples use the others.
#![cfg_attr(not(target_arch = "wasm32"), allow(unused_crate_dependencies))]
#![deny(unsafe_code)] // `wasm-bindgen` generates some, and allows it.

#[cfg(target_arch = "wasm32")]
#[allow(unreachable_pub, clippy::incompatible_msrv)] // JavaScript uses them.
mod bindings;
#[cfg(any(feature = "measure", not(target_arch = "wasm32")))]
pub mod checks;
#[cfg(any(feature = "play", feature = "write"))]
#[allow(dead_code)] // `write` needs only some of it.
mod codec;
#[cfg(feature = "play")]
mod decode;
mod decoder;
#[cfg(feature = "desktop")]
pub mod desktop;
#[cfg(feature = "encode")]
mod encode;
#[cfg(all(feature = "encode", feature = "opus"))]
mod encode_sound;
mod encoder;
mod error;
#[cfg(any(feature = "measure", not(target_arch = "wasm32")))]
pub mod pictures;
pub mod pixels;
#[cfg(feature = "record")]
mod record;
#[cfg(feature = "play")]
mod recording;
#[cfg(any(feature = "measure", not(target_arch = "wasm32")))]
pub mod speed;
#[cfg(feature = "write")]
mod write;

#[cfg(any(feature = "play", feature = "write"))]
pub use codec::{video_codec, video_codec_name};
#[cfg(feature = "play")]
pub use decode::{DecodedSound, PictureDecoder, PictureInfo, SoundDecoder};
pub use decoder::{Picture, WebmDecoder};
#[cfg(feature = "encode")]
pub use encode::{EncodedPicture, PictureEncoder, PictureEncoderOptions};
#[cfg(all(feature = "encode", feature = "opus"))]
pub use encode_sound::SoundEncoder;
pub use encoder::{default_bitrate, Codec, EncoderOptions, Transparency, WebmEncoder};
pub use error::Error;
#[cfg(feature = "record")]
pub use record::{Environment, Recorder, RecorderOptions};
#[cfg(feature = "play")]
pub use recording::{ChapterInfo, Frame, RecordingReader, TrackCodec, TrackInfo, TrackKind};
#[cfg(feature = "write")]
pub use write::{FileWriter, FileWriterOptions, SoundTrack, WriterKey};
