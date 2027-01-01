use core::fmt;
use std::path::Path;

use crate::ImageError;

/// An image file format.
///
/// WebP, JPEG and AVIF have a feature. Without it, loading and saving give [`ImageError::Unsupported`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImageFormat {
    /// Portable Network Graphics.
    Png,
    /// Uncompressed 32-bit Windows bitmap, stored from top to bottom.
    Bmp,
    /// WebP, lossy or lossless. Only the first frame of an animation is loaded.
    WebP,
    /// JPEG, which always loses something when it is saved, and has no transparency.
    Jpeg,
    /// AVIF, which always loses something when it is saved. Only the main picture of an animation is loaded.
    Avif,
}

impl ImageFormat {
    /// Returns the format matching the extension of `path`, ignoring ASCII case.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::UnknownExtension`] if the extension is missing or is not `png`, `bmp`, `webp`, `jpg`,
    /// `jpeg` or `avif`.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, ImageError> {
        // `Path::extension` finds none in `.png`, which the native implementation accepts.
        let name = path.as_ref().file_name().unwrap_or_default().as_encoded_bytes();
        let extension = match name.iter().rposition(|&byte| byte == b'.') {
            Some(dot) => &name[dot + 1..],
            None => &[],
        };

        if extension.eq_ignore_ascii_case(b"png") {
            Ok(Self::Png)
        } else if extension.eq_ignore_ascii_case(b"bmp") {
            Ok(Self::Bmp)
        } else if extension.eq_ignore_ascii_case(b"webp") {
            Ok(Self::WebP)
        } else if extension.eq_ignore_ascii_case(b"jpg") || extension.eq_ignore_ascii_case(b"jpeg") {
            Ok(Self::Jpeg)
        } else if extension.eq_ignore_ascii_case(b"avif") {
            Ok(Self::Avif)
        } else {
            Err(ImageError::UnknownExtension)
        }
    }

    /// Whether images can be saved in this format, with the features of this build.
    #[must_use]
    pub fn can_be_saved(self) -> bool {
        match self {
            Self::Png | Self::Bmp => true,
            Self::WebP => cfg!(feature = "webp"),
            Self::Jpeg => cfg!(feature = "jpeg"),
            Self::Avif => cfg!(feature = "avif"),
        }
    }
}

impl fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Png => "PNG",
            Self::Bmp => "BMP",
            Self::WebP => "WebP",
            Self::Jpeg => "JPEG",
            Self::Avif => "AVIF",
        })
    }
}
