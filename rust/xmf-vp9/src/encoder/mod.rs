//! The real-time encoder of libvpx 1.10.0, for the configurations that XMF uses.
//!
//! Translated from libvpx (BSD-3-Clause, see `NOTICE.md`). The output is the same, bit for bit, so the code keeps the
//! decisions of the original even where they look odd.

mod bitstream;
mod block;
mod boolcoder;
mod config;
mod cost;
mod dsp;
mod dsp_avx2;
mod error;
mod estimate;
mod estimate_inter;
mod forward;
mod forward_avx2;
mod frame;
mod image;
mod inter;
mod loopfilter;
mod motion;
mod network_partition;
mod partition;
mod picture;
mod quantize;
mod quantize_avx2;
mod ratecontrol;
mod rd;
mod rdo;
mod rdo_inter;
mod residual;
mod speed;
mod stream;
mod subexp;
mod tile;
mod token;
mod variance_partition;
mod vector;

#[cfg(test)]
mod conformance;
#[cfg(test)]
mod scene;

pub use config::{EncoderConfig, Timebase};
pub use error::{ConfigError, EncodeError};
pub use image::{Image, ImagePlane};
pub use speed::Speed;
pub use stream::{Encoder, FrameFlags, Packet, References};
