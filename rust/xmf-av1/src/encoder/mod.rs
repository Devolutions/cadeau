//! Encoder for live screen recording, and for single pictures.

mod analysis;
mod changes;
mod coding;
mod config;
mod costs;
mod direction;
mod distortion;
mod error;
mod frame;
mod headers;
mod history;
mod image;
mod memory;
mod motion;
mod moves;
mod palette;
mod picture;
mod quantize;
mod rate;
mod samples;
#[cfg(test)]
#[path = "../../tests/screen/mod.rs"]
mod screen;
mod stream;
mod tile;
mod units;

pub use config::EncoderConfig;
pub use error::{ConfigError, EncodeError};
pub use image::{Image, ImagePlane};
pub use picture::{encode_picture, PictureConfig};
pub use stream::{Encoder, Packet};
