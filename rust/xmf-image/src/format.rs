use core::fmt;
use std::path::Path;

use crate::ImageError;

/// An image file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImageFormat {
    /// Portable Network Graphics.
    Png,
    /// Uncompressed 32-bit Windows bitmap, stored from top to bottom.
    Bmp,
}

impl ImageFormat {
    /// Returns the format matching the extension of `path`, ignoring ASCII case.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::UnknownExtension`] if the extension is missing or is neither `png` nor `bmp`.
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
        } else {
            Err(ImageError::UnknownExtension)
        }
    }
}

impl fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Png => "PNG",
            Self::Bmp => "BMP",
        })
    }
}
