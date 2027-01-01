//! Tests of the public API, with images generated on the fly.

use png as _; // Dependency of the library, not used here so that the expected values do not depend on it.
#[cfg(not(feature = "jpeg"))]
use xmf_jpeg as _;
#[cfg(not(feature = "webp"))]
use xmf_webp as _;

mod avif;
mod bmp;
mod features;
mod files;
mod generator;
#[cfg(feature = "jpeg")]
mod jpeg;
mod malformed;
mod png_decoding;
mod reference;
mod round_trip;
#[cfg(feature = "webp")]
mod webp;
