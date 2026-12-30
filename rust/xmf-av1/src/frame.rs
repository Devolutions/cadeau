//! Frames that the decoder gives.

use std::fmt;
use std::sync::Arc;

use bytemuck::Pod;

use crate::header::{Colour, FrameSize};
use crate::picture;

/// Chroma subsampling of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromaFormat {
    /// There are no chroma planes.
    Monochrome,
    /// 4:2:0: chroma planes have half the width and half the height.
    I420,
    /// 4:4:4: chroma planes have the same size as the luma plane.
    I444,
}

/// Range of the sample values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorRange {
    /// Limited range: 16 to 235 for 8-bit luma.
    Studio,
    /// Full range: 0 to 255 for 8-bit samples.
    Full,
}

/// Samples of the planes: bytes with 8 bits, or else 16-bit words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Samples {
    Eight([picture::Plane<u8>; 3]),
    Ten([picture::Plane<u16>; 3]),
}

/// What does not change between the frames of a sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Format {
    pub chroma: ChromaFormat,
    pub range: ColorRange,
    /// `matrix_coefficients`
    pub matrix: u8,
}

impl Format {
    pub(crate) fn new(colour: &Colour) -> Self {
        Self {
            chroma: match (colour.is_monochrome, colour.subsampling_x) {
                (true, _) => ChromaFormat::Monochrome,
                (false, true) => ChromaFormat::I420,
                (false, false) => ChromaFormat::I444,
            },
            range: if colour.is_full_range {
                ColorRange::Full
            } else {
                ColorRange::Studio
            },
            matrix: colour.matrix,
        }
    }
}

/// One plane of a [`Frame`].
///
/// Two planes are equal if their samples are, whatever their stride.
#[derive(Clone, Copy)]
pub struct Plane<'a> {
    data: &'a [u8],
    stride: usize,
    row_len: usize,
    width: u32,
    height: u32,
}

impl<'a> Plane<'a> {
    fn new<S: Pod>(plane: &'a picture::Plane<S>) -> Self {
        let sample_len = size_of::<S>();
        let len = plane.stride * plane.height;
        Self {
            data: bytemuck::cast_slice(&plane.samples[..len]),
            stride: plane.stride * sample_len,
            row_len: plane.width * sample_len,
            width: plane.width as u32,
            height: plane.height as u32,
        }
    }

    /// Samples of the plane: `stride * height` bytes.
    ///
    /// A sample is one byte if the bit depth is 8. Otherwise it is two bytes, in native byte order. There can be padding
    /// at the end of the rows, with any values.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Distance between the starts of two rows, in bytes.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// Number of samples per row.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Number of rows.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The rows from top to bottom, in bytes, without padding.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &'a [u8]> {
        let row_len = self.row_len;
        self.data
            .chunks_exact(self.stride.max(1))
            .map(move |row| &row[..row_len])
    }
}

impl PartialEq for Plane<'_> {
    fn eq(&self, other: &Self) -> bool {
        (self.width, self.height) == (other.width, other.height) && self.rows().eq(other.rows())
    }
}

impl Eq for Plane<'_> {}

impl fmt::Debug for Plane<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plane")
            .field("stride", &self.stride)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// A decoded frame, returned by [`Decoder::next_frame`]. Its copies share the samples.
///
/// [`Decoder::next_frame`]: crate::Decoder::next_frame
#[derive(Clone)]
pub struct Frame {
    samples: Arc<Samples>,
    format: Format,
    size: FrameSize,
}

impl Frame {
    pub(crate) fn new(samples: Arc<Samples>, format: Format, size: FrameSize) -> Self {
        Self { samples, format, size }
    }

    pub(crate) fn into_samples(self) -> Arc<Samples> {
        self.samples
    }

    /// Width in samples.
    #[allow(clippy::misnamed_getters)] // The other width is from before the super-resolution.
    pub fn width(&self) -> u32 {
        self.size.upscaled_width
    }

    /// Height in samples.
    pub fn height(&self) -> u32 {
        self.size.height
    }

    /// Width that the stream asks to show.
    pub fn render_width(&self) -> u32 {
        self.size.render_width
    }

    /// Height that the stream asks to show.
    pub fn render_height(&self) -> u32 {
        self.size.render_height
    }

    /// Bits of each sample: 8 or 10.
    pub fn bit_depth(&self) -> u8 {
        match *self.samples {
            Samples::Eight(_) => 8,
            Samples::Ten(_) => 10,
        }
    }

    /// Subsampling of the chroma planes.
    pub fn chroma_format(&self) -> ChromaFormat {
        self.format.chroma
    }

    /// Range of the values.
    pub fn color_range(&self) -> ColorRange {
        self.format.range
    }

    /// Matrix between the planes and the colors, with the values of ITU-T H.273: 1 for BT.709, 2 if it is not
    /// specified, 5 and 6 for BT.601, 9 for BT.2020. With 0, the planes are green, blue and red.
    pub fn matrix_coefficients(&self) -> u8 {
        self.format.matrix
    }

    /// The Y, U and V planes. The last two are empty in monochrome frames.
    pub fn planes(&self) -> [Plane<'_>; 3] {
        match &*self.samples {
            Samples::Eight(planes) => planes.each_ref().map(Plane::new),
            Samples::Ten(planes) => planes.each_ref().map(Plane::new),
        }
    }
}

impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        (self.format, self.size, self.bit_depth()) == (other.format, other.size, other.bit_depth())
            && self.planes() == other.planes()
    }
}

impl Eq for Frame {}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width())
            .field("height", &self.height())
            .field("bit_depth", &self.bit_depth())
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}
