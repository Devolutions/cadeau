use core::fmt;
use std::sync::Arc;

use crate::common::plane::Plane as CodedPlane;
use crate::decoder::{ChromaFormat, ColorInfo, Output, Picture, Planes};

/// One plane of a [`Frame`].
///
/// Two planes are equal if their samples are, whatever their stride.
///
/// The samples are bytes, or `u16` for [`Frame::deep_planes`].
#[derive(Clone, Copy)]
pub struct Plane<'a, P = u8> {
    data: &'a [P],
    stride: usize,
    width: u32,
    height: u32,
}

impl<'a, P> Plane<'a, P> {
    /// Samples of the plane. A row starts every [`stride`](Self::stride) samples.
    ///
    /// There is padding between the rows, with any values.
    pub fn data(&self) -> &'a [P] {
        self.data
    }

    /// Distance between the starts of two rows, in samples.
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
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &'a [P]> {
        let width = self.width as usize;
        self.data.chunks(self.stride).map(move |row| &row[..width])
    }
}

impl<P: PartialEq> PartialEq for Plane<'_, P> {
    fn eq(&self, other: &Self) -> bool {
        (self.width, self.height) == (other.width, other.height) && self.rows().eq(other.rows())
    }
}

impl<P: Eq> Eq for Plane<'_, P> {}

impl<P> fmt::Debug for Plane<'_, P> {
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
/// The samples have 8 bits, and the chroma planes have half the width and half the height (4:2:0), unless the decoder
/// accepts [other formats](crate::DecoderConfig::any_format). They are shared with the decoder: a clone does not copy
/// them.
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

    /// How the chroma planes are subsampled.
    pub fn chroma_format(&self) -> ChromaFormat {
        self.picture.format.chroma
    }

    /// Numbers of bits of the luma and of the chroma samples.
    pub fn bit_depths(&self) -> [u8; 2] {
        self.picture.format.depths
    }

    /// The Y, U and V planes.
    ///
    /// If the frame has an odd size, the last samples of subsampled planes are only for one pixel.
    ///
    /// # Panics
    ///
    /// Panics if the samples have more than 8 bits, which only happens with [`DecoderConfig::any_format`]. Use
    /// [`deep_planes`](Self::deep_planes) then.
    ///
    /// [`DecoderConfig::any_format`]: crate::DecoderConfig::any_format
    pub fn planes(&self) -> [Plane<'_>; 3] {
        self.part(self.bytes(), self.picture.visible_from, self.picture.visible_size)
    }

    /// The Y, U and V planes without the cropping. Their sizes are multiples of 16 pixels.
    ///
    /// Remote desktops can keep something else than an image in a frame, and then have their own way to crop it.
    ///
    /// # Panics
    ///
    /// Panics if the samples have more than 8 bits, like [`planes`](Self::planes).
    pub fn coded_planes(&self) -> [Plane<'_>; 3] {
        let planes = self.bytes();
        let size = [planes[0].width(), planes[0].height()];
        self.part(
            planes,
            [0; 2],
            size.map(|size| u32::try_from(size).expect("the size of a picture is limited")),
        )
    }

    /// The Y, U and V planes if the samples have more than 8 bits, which needs the feature `deep-color`.
    ///
    /// The values are in the lowest bits. The luma and the chroma can have [different sizes](Self::bit_depths).
    pub fn deep_planes(&self) -> Option<[Plane<'_, u16>; 3]> {
        match &self.picture.planes {
            Planes::Bytes(_) => None,
            #[cfg(feature = "deep-color")]
            Planes::Words(planes) => Some(self.part(planes, self.picture.visible_from, self.picture.visible_size)),
        }
    }

    fn bytes(&self) -> &[CodedPlane<u8>; 3] {
        match &self.picture.planes {
            Planes::Bytes(planes) => planes,
            #[cfg(feature = "deep-color")]
            Planes::Words(_) => panic!("the samples have more than 8 bits"),
        }
    }

    fn part<'a, P: Copy + Default>(
        &self,
        planes: &'a [CodedPlane<P>; 3],
        from: [u32; 2],
        size: [u32; 2],
    ) -> [Plane<'a, P>; 3] {
        let chroma_divisors = match self.picture.format.chroma {
            ChromaFormat::Gray | ChromaFormat::Yuv420 => [2, 2],
            ChromaFormat::Yuv422 => [2, 1],
            ChromaFormat::Yuv444 => [1, 1],
        };
        let plane = |i: usize, [across, down]: [u32; 2]| {
            let plane = &planes[i];
            let [x, y] = [from[0] / across, from[1] / down];
            let [width, height] = [size[0].div_ceil(across), size[1].div_ceil(down)];
            let stride = plane.stride();
            let len = (height as usize - 1) * stride + width as usize;
            Plane {
                data: &plane.samples()[plane.position(x as usize, y as usize)..][..len],
                stride,
                width,
                height,
            }
        };
        [plane(0, [1, 1]), plane(1, chroma_divisors), plane(2, chroma_divisors)]
    }

    pub(crate) fn new(Output { picture, is_late }: Output) -> Self {
        Self { picture, is_late }
    }
}

impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        if self.color() != other.color() || self.picture.format != other.picture.format {
            return false;
        }
        if let Some(planes) = self.deep_planes() {
            return Some(planes) == other.deep_planes();
        }
        self.planes() == other.planes()
    }
}

impl Eq for Frame {}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width())
            .field("height", &self.height())
            .field("chroma_format", &self.chroma_format())
            .field("bit_depths", &self.bit_depths())
            .field("color", &self.color())
            .finish_non_exhaustive()
    }
}
