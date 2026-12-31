//! Encoder for live screen recording.

mod analysis;
mod changes;
mod coding;
mod config;
mod costs;
mod distortion;
mod error;
mod headers;
mod history;
mod image;
mod memory;
mod motion;
mod moves;
mod palette;
mod quantize;
mod rate;
mod samples;
mod stream;
mod tile;
mod units;

pub use config::EncoderConfig;
pub use error::{ConfigError, EncodeError};
pub use image::{Image, ImagePlane};
pub use stream::{Encoder, Packet};
