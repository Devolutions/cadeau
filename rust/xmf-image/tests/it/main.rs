//! Tests of the public API, with images generated on the fly.

use png as _; // Dependency of the library, not used here so that the expected values do not depend on it.

mod avif;
mod bmp;
mod files;
mod generator;
mod jpeg;
mod malformed;
mod png_decoding;
mod reference;
mod round_trip;
mod webp;
