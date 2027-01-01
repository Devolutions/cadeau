use core::fmt;
use std::sync::Arc;

use crate::decoder::{ColorInfo, Output, Picture};

/// One plane of a [`Frame`].
///
/// Two planes are equal if their samples are, whatever their stride.
#[derive(Clone, Copy)]
pub struct Plane<'a> {
    data: &'a [u8],
    stride: usize,
    width: u32,
    height: u32,
}

impl<'a> Plane<'a> {
    /// Samples of the plane, one byte each. A row starts every [`stride`](Self::stride) bytes.
    ///
    /// There is padding between the rows, with any values.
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

    /// The rows from top to bottom, without padding.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &'a [u8]> {
        let width = self.width as usize;
        self.data.chunks(self.stride).map(move |row| &row[..width])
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

/// A decoded frame, returned by [`Decoder::next_frame`].
///
/// The samples have 8 bits, and the chroma planes have half the width and half the height (4:2:0). They are shared with
/// the decoder: a clone does not copy them.
///
/// [`Decoder::next_frame`]: crate::Decoder::next_frame
#[derive(Clone)]
pub struct Frame {
    picture: Arc<Picture>,
    is_late: bool,
}

impl Frame {
    /// Width of the frame after cropping, in pixels.
    pub fn width(&self) -> u32 {
        self.picture.visible_size[0]
    }

    /// Height of the frame after cropping, in pixels.
    pub fn height(&self) -> u32 {
        self.picture.visible_size[1]
    }

    /// Color description written in the stream.
    pub fn color(&self) -> ColorInfo {
        self.picture.color
    }

    /// Whether the decoder already gave a frame that should be shown after this one.
    ///
    /// This only happens with [`DecoderConfig::low_delay`] in streams that reorder their frames, and in streams that
    /// reorder more of them than they announce.
    ///
    /// [`DecoderConfig::low_delay`]: crate::DecoderConfig::low_delay
    pub fn is_late(&self) -> bool {
        self.is_late
    }

    /// The Y, U and V planes.
    pub fn planes(&self) -> [Plane<'_>; 3] {
        self.part(self.picture.visible_from, self.picture.visible_size)
    }

    /// The Y, U and V planes without the cropping. Their sizes are multiples of 16 pixels.
    ///
    /// Remote desktops can keep something else than an image in a frame, and then have their own way to crop it.
    pub fn coded_planes(&self) -> [Plane<'_>; 3] {
        let plane = &self.picture.planes[0];
        let size = [plane.width(), plane.height()];
        self.part(
            [0; 2],
            size.map(|size| u32::try_from(size).expect("the size of a picture is limited")),
        )
    }

    fn part(&self, from: [u32; 2], size: [u32; 2]) -> [Plane<'_>; 3] {
        let plane = |i: usize, divisor: u32| {
            let plane = &self.picture.planes[i];
            let [x, y] = from.map(|start| (start / divisor) as usize);
            let [width, height] = size.map(|size| size / divisor);
            let stride = plane.stride();
            let len = (height as usize - 1) * stride + width as usize;
            Plane {
                data: &plane.samples()[plane.position(x, y)..][..len],
                stride,
                width,
                height,
            }
        };
        [plane(0, 1), plane(1, 2), plane(2, 2)]
    }

    pub(crate) fn new(Output { picture, is_late }: Output) -> Self {
        Self { picture, is_late }
    }
}

impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        self.color() == other.color() && self.planes() == other.planes()
    }
}

impl Eq for Frame {}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width())
            .field("height", &self.height())
            .field("color", &self.color())
            .finish_non_exhaustive()
    }
}
