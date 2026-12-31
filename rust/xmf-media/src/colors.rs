use xmf_color::{Matrix, Range};
use xmf_webm::VideoSettings;

/// Meaning of the samples of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Colors {
    /// Matrix, as a code of H.273. [`UNKNOWN_MATRIX`](Self::UNKNOWN_MATRIX) when nothing tells it.
    pub matrix: u32,
    /// Meaning of the lowest and highest values, or `None` when nothing tells it.
    pub range: Option<Range>,
}

impl Colors {
    /// Code of H.273 for a matrix that is not known.
    pub const UNKNOWN_MATRIX: u32 = 2;

    /// Colors that nothing describes.
    pub const UNKNOWN: Self = Self {
        matrix: Self::UNKNOWN_MATRIX,
        range: None,
    };

    /// Returns what a WebM file tells about the colors of a track, or `None` if it tells nothing.
    ///
    /// A matrix of 0 without a range counts as nothing: it is what a program writes when it did not set the colors.
    #[must_use]
    pub fn from_webm(video: &VideoSettings) -> Option<Self> {
        let colour = video.colour.as_ref()?;
        let matrix = colour.matrix_coefficients.and_then(|code| u32::try_from(code).ok());
        let colors = Self {
            matrix: matrix.unwrap_or(Self::UNKNOWN_MATRIX),
            range: match colour.range {
                Some(1) => Some(Range::Studio),
                Some(2) => Some(Range::Full),
                _ => None,
            },
        };
        (colors.matrix != 0 || colors.range.is_some()).then_some(colors)
    }

    pub(crate) fn new(matrix: u32, is_full_range: bool) -> Self {
        Self {
            matrix,
            range: Some(if is_full_range { Range::Full } else { Range::Studio }),
        }
    }

    /// Uses the colors of the file for a stream that does not tell its own.
    ///
    /// VP9 and H.264 streams without colors have the studio range, but the encoder may just not have been told.
    pub(crate) fn or(self, of_file: Self) -> Self {
        if self.matrix == Self::UNKNOWN_MATRIX {
            Self {
                matrix: of_file.matrix,
                range: of_file.range.or(self.range),
            }
        } else {
            self
        }
    }

    /// Returns `None` if the conversion to BGRA does not have this matrix.
    pub(crate) fn for_conversion(self) -> Option<(Matrix, Range)> {
        let matrix = match self.matrix {
            0 => Matrix::Identity,
            1 | Self::UNKNOWN_MATRIX => Matrix::Bt709,
            4 => Matrix::Fcc,
            5 | 6 => Matrix::Bt601,
            7 => Matrix::Smpte240,
            9 => Matrix::Bt2020,
            _ => return None,
        };
        Some((matrix, self.range.unwrap_or(Range::Full)))
    }
}
