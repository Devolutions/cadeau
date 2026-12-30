//! Frames that the decoder gives.

use std::fmt;
use std::sync::Arc;

use bytemuck::Pod;

use crate::picture::Plane;

/// Subsampling of the chroma planes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromaFormat {
    /// There are no chroma planes.
    Monochrome,
    /// 4:2:0: the chroma planes have half the width and half the height.
    I420,
    /// 4:4:4: all planes have the same size.
    I444,
}

/// Samples of the planes: bytes with 8 bits, or else 16-bit words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Samples {
    Eight([Plane<u8>; 3]),
    Ten([Plane<u16>; 3]),
}

/// A decoded frame. Its copies share the samples.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    pub(crate) samples: Arc<Samples>,
    pub(crate) format: ChromaFormat,
    pub(crate) render_size: (u32, u32),
}

/// A plane of a [`Frame`].
#[derive(Debug, Clone, Copy)]
pub struct PlaneView<'a> {
    data: &'a [u8],
    stride: usize,
    row_len: usize,
    width: usize,
    height: usize,
}

impl<'a> PlaneView<'a> {
    fn new<S: Pod>(plane: &'a Plane<S>) -> Self {
        let size = size_of::<S>();
        Self {
            data: bytemuck::cast_slice(&plane.samples),
            stride: plane.stride * size,
            row_len: plane.width * size,
            width: plane.width,
            height: plane.height,
        }
    }

    /// Samples of the plane: one byte each if the bit depth is 8, or else two bytes in native order.
    ///
    /// There can be padding after each row and after the last one, with any values.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Distance between the starts of two rows, in bytes.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// Number of samples in each row.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Number of rows.
    pub fn height(&self) -> usize {
        self.height
    }

    /// The rows from top to bottom, in bytes, without padding.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &'a [u8]> {
        let row_len = self.row_len;
        let rows = self.data.chunks_exact(self.stride.max(1)).take(self.height);
        rows.map(move |row| &row[..row_len])
    }
}

impl Frame {
    /// Width in samples.
    pub fn width(&self) -> usize {
        self.planes()[0].width
    }

    /// Height in samples.
    pub fn height(&self) -> usize {
        self.planes()[0].height
    }

    /// The width and the height that the stream asks to show.
    pub fn render_size(&self) -> (u32, u32) {
        self.render_size
    }

    /// Bits of each sample: 8 or 10.
    pub fn bit_depth(&self) -> u8 {
        match *self.samples {
            Samples::Eight(_) => 8,
            Samples::Ten(_) => 10,
        }
    }

    pub fn format(&self) -> ChromaFormat {
        self.format
    }

    /// The Y, U and V planes. The last two are empty in monochrome frames.
    pub fn planes(&self) -> [PlaneView<'_>; 3] {
        match &*self.samples {
            Samples::Eight(planes) => planes.each_ref().map(PlaneView::new),
            Samples::Ten(planes) => planes.each_ref().map(PlaneView::new),
        }
    }
}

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
