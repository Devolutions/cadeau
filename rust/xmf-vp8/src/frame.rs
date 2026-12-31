use core::fmt;

use crate::common::frame::FrameBuffer;

/// One plane of a [`Frame`].
#[derive(Clone, Copy)]
pub struct Plane<'a> {
    data: &'a [u8],
    stride: usize,
    width: u32,
    height: u32,
}

impl<'a> Plane<'a> {
    /// `data` ends with the last sample of the last row.
    pub(crate) fn new(data: &'a [u8], stride: usize, width: u32, height: u32) -> Self {
        Self {
            data,
            stride,
            width,
            height,
        }
    }

    /// Samples of the plane, one byte each, from the first one to the last one.
    ///
    /// There are bytes between the rows that are not part of the picture: see [`stride`](Self::stride).
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Distance between the starts of two rows, in bytes. It is larger than the width.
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

    /// The rows from top to bottom, without what is between them.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &'a [u8]> {
        let width = self.width as usize;
        self.data.chunks(self.stride).map(move |row| &row[..width])
    }
}

/// Compares the pictures. The strides and the bytes between the rows do not matter.
impl PartialEq for Plane<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.rows().eq(other.rows())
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

/// A decoded frame, returned by [`Decoder::next_frame`].
///
/// VP8 only has 8-bit 4:2:0 frames: the chroma planes have half the width and half the height, rounded up. The stream
/// does not say what the color space and the range are.
///
/// [`Decoder::next_frame`]: crate::Decoder::next_frame
#[derive(Clone, Default)]
pub struct Frame {
    width: u32,
    height: u32,
    pub(crate) buffer: FrameBuffer,
}

impl Frame {
    /// Returns `None` if there is not enough memory. The size must not be zero.
    pub(crate) fn new(width: u32, height: u32) -> Option<Self> {
        let mbs = |size: u32| size.div_ceil(16) as usize;
        Some(Self {
            width,
            height,
            buffer: FrameBuffer::new(mbs(width), mbs(height))?,
        })
    }

    /// Width of the frame, in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height of the frame, in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The Y, U and V planes.
    pub fn planes(&self) -> [Plane<'_>; 3] {
        let plane = |p: usize, width: u32, height: u32| {
            let buffer = &self.buffer.planes[p];
            let len = (height as usize - 1) * buffer.stride + width as usize;
            Plane {
                data: &buffer.data[buffer.at(0, 0)..][..len],
                stride: buffer.stride,
                width,
                height,
            }
        };
        let (chroma_width, chroma_height) = (self.width.div_ceil(2), self.height.div_ceil(2));
        [
            plane(0, self.width, self.height),
            plane(1, chroma_width, chroma_height),
            plane(2, chroma_width, chroma_height),
        ]
    }
}

/// Compares the pictures. What is out of them does not matter.
impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        self.planes() == other.planes()
    }
}

impl Eq for Frame {}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}
