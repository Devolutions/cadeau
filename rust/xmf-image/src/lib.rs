//! Loads and saves the images used by XMF, without any C dependency.
//!
//! Pixels are 32-bit BGRA, stored from the top row to the bottom row. Rows are `step` bytes apart, which may be more
//! than `width * 4` when saving. Alpha is straight, not premultiplied.
//!
//! [`Image`] owns the pixels of a loaded image. [`ImageView`] borrows pixels to save them.
//!
//! # Examples
//!
//! ```
//! use xmf_image::{Image, ImageFormat, ImageView};
//!
//! # fn main() -> Result<(), xmf_image::ImageError> {
//! let blue_and_red = [255, 0, 0, 255, 0, 0, 255, 255];
//! let encoded = ImageView::new(&blue_and_red, 2, 1, 8)?.encode(ImageFormat::Png)?;
//!
//! let image = Image::decode(&encoded, ImageFormat::Png)?;
//! assert_eq!((image.width(), image.height(), image.step()), (2, 1, 8));
//! assert_eq!(image.data(), blue_and_red);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod avif;
mod bmp;
mod error;
mod format;
mod image;
mod jpeg;
mod png;
mod webp;

#[cfg(test)]
use libloading as _; // Only used by the integration tests.

pub use crate::avif::AvifQuality;
pub use crate::error::ImageError;
pub use crate::format::ImageFormat;
pub use crate::image::{DecodeOptions, EncodeOptions, Image, ImageView, PixelBuffer, PngCompression, WebPCompression};
pub use xmf_jpeg::Quality as JpegQuality;
pub use xmf_webp::{LosslessLevel, LossyQuality};
