use core::fmt;
use std::sync::Arc;

use crate::codec::frame::{Frame as CodecFrame, Planes, Samples};
use crate::codec::sample::Sample;
use crate::error::{DecodeError, Result};

/// Chroma subsampling of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromaFormat {
    /// 4:2:0: chroma planes have half the width and half the height.
    I420,
    /// 4:2:2: chroma planes have half the width.
    I422,
    /// 4:4:0: chroma planes have half the height.
    I440,
    /// 4:4:4: chroma planes have the same size as the luma plane.
    I444,
}

/// Color space written in the stream.
///
/// The discriminants are those of the bitstream and of `vpx_color_space_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ColorSpace {
    /// Not specified.
    Unknown = 0,
    /// ITU-R BT.601.
    Bt601 = 1,
    /// ITU-R BT.709.
    Bt709 = 2,
    /// SMPTE 170M.
    Smpte170 = 3,
    /// SMPTE 240M.
    Smpte240 = 4,
    /// ITU-R BT.2020.
    Bt2020 = 5,
    /// Reserved value.
    Reserved = 6,
    /// sRGB: the planes are green, blue and red.
    Srgb = 7,
}

impl ColorSpace {
    /// `value` is a field of 3 bits.
    fn from_bits(value: u8) -> Self {
        match value {
            1 => Self::Bt601,
            2 => Self::Bt709,
            3 => Self::Smpte170,
            4 => Self::Smpte240,
            5 => Self::Bt2020,
            6 => Self::Reserved,
            7 => Self::Srgb,
            _ => Self::Unknown,
        }
    }
}

/// Range of the sample values.
///
/// The discriminants are those of the bitstream and of `vpx_color_range_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ColorRange {
    /// Limited range: 16 to 235 for 8-bit luma.
    Studio = 0,
    /// Full range: 0 to 255 for 8-bit samples.
    Full = 1,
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
        self.data.chunks_exact(self.stride).map(move |row| &row[..row_len])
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
/// [`Decoder::next_frame`]: crate::Decoder::next_frame
#[derive(Clone)]
pub struct Frame {
    width: u32,
    height: u32,
    render_width: u32,
    render_height: u32,
    bit_depth: u8,
    chroma_format: ChromaFormat,
    color_space: ColorSpace,
    color_range: ColorRange,
    chroma_width: u32,
    chroma_height: u32,
    storage: Storage,
}

/// Where the samples of a frame are.
#[derive(Clone)]
enum Storage {
    /// In a frame of the decoder. This is faster, but only possible if each plane is in one piece and has 8 bits.
    Shared(Arc<CodecFrame>),
    /// In rows without padding.
    Copied([Vec<u8>; 3]),
}

impl Frame {
    /// Bytes allocated for the copies of the planes.
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        match &self.storage {
            Storage::Shared(_) => 0,
            Storage::Copied(planes) => planes.iter().map(Vec::capacity).sum(),
        }
    }

    /// Width of the frame, in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height of the frame, in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Width at which the stream asks to show the frame.
    ///
    /// Only a hint: the planes have the size given by [`width`](Self::width) and [`height`](Self::height).
    pub fn render_width(&self) -> u32 {
        self.render_width
    }

    /// Height at which the stream asks to show the frame. See [`render_width`](Self::render_width).
    pub fn render_height(&self) -> u32 {
        self.render_height
    }

    /// Bits per sample: 8, 10 or 12.
    pub fn bit_depth(&self) -> u8 {
        self.bit_depth
    }

    /// Chroma subsampling.
    pub fn chroma_format(&self) -> ChromaFormat {
        self.chroma_format
    }

    /// Color space written in the stream.
    ///
    /// `XmfVpxEncoder` does not write it: the frames of its streams have [`ColorSpace::Unknown`] and
    /// [`ColorRange::Studio`], although they are full range BT.709.
    pub fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    /// Range of the sample values, as written in the stream. See [`color_space`](Self::color_space).
    pub fn color_range(&self) -> ColorRange {
        self.color_range
    }

    /// The Y, U and V planes.
    pub fn planes(&self) -> [Plane<'_>; 3] {
        let bytes_per_sample = if self.bit_depth == 8 { 1 } else { 2 };
        let plane = |p: usize, width: u32, height: u32| {
            let row_len = width as usize * bytes_per_sample;
            let (data, stride) = match &self.storage {
                Storage::Shared(frame) => shared_plane(frame, p).expect("only such frames are shared"),
                Storage::Copied(planes) => (planes[p].as_slice(), row_len),
            };
            Plane {
                data,
                stride,
                row_len,
                width,
                height,
            }
        };
        [
            plane(0, self.width, self.height),
            plane(1, self.chroma_width, self.chroma_height),
            plane(2, self.chroma_width, self.chroma_height),
        ]
    }

    /// The buffers for the next frame, if this one is a copy.
    pub(crate) fn into_buffers(self) -> [Vec<u8>; 3] {
        match self.storage {
            Storage::Shared(_) => Default::default(),
            Storage::Copied(planes) => planes,
        }
    }

    /// The visible part of `source`. If it has to be copied, this uses the `buffers` that have the same size.
    pub(crate) fn new(source: Arc<CodecFrame>, buffers: [Vec<u8>; 3]) -> Result<Self> {
        let info = source.info;
        let storage = if (0..3).all(|p| shared_plane(&source, p).is_some()) {
            Storage::Shared(source)
        } else {
            Storage::Copied(match &source.samples {
                Samples::Bytes(planes) => copy_planes(planes, 1, buffers, |out, row| out.extend_from_slice(row)),
                Samples::Words(planes) => copy_planes(planes, 2, buffers, |out, row| {
                    out.extend(row.iter().flat_map(|sample| sample.to_ne_bytes()));
                }),
            }?)
        };
        Ok(Self {
            width: info.width,
            height: info.height,
            render_width: info.render_width,
            render_height: info.render_height,
            bit_depth: info.bit_depth,
            chroma_format: match (info.ss_x, info.ss_y) {
                (true, true) => ChromaFormat::I420,
                (true, false) => ChromaFormat::I422,
                (false, true) => ChromaFormat::I440,
                (false, false) => ChromaFormat::I444,
            },
            color_space: ColorSpace::from_bits(info.color_space),
            color_range: if info.color_range {
                ColorRange::Full
            } else {
                ColorRange::Studio
            },
            chroma_width: (info.width + u32::from(info.ss_x)) >> u32::from(info.ss_x),
            chroma_height: (info.height + u32::from(info.ss_y)) >> u32::from(info.ss_y),
            storage,
        })
    }
}

impl PartialEq for Frame {
    fn eq(&self, other: &Self) -> bool {
        let format = |frame: &Self| {
            (
                (frame.render_width, frame.render_height),
                (frame.bit_depth, frame.chroma_format),
                (frame.color_space, frame.color_range),
            )
        };
        format(self) == format(other) && self.planes() == other.planes()
    }
}

impl Eq for Frame {}

/// The visible rows of a plane and their stride, if they are in one piece and have 8 bits.
fn shared_plane(frame: &CodecFrame, plane: usize) -> Option<(&[u8], usize)> {
    match &frame.samples {
        Samples::Bytes(planes) => Some((planes.whole_plane(plane)?, planes.strides[plane])),
        Samples::Words(_) => None,
    }
}

/// Copies the visible part of planes, as bytes, into the given buffers if they have the right size.
fn copy_planes<S: Sample>(
    source: &Planes<S>,
    bytes_per_sample: usize,
    mut planes: [Vec<u8>; 3],
    append: impl Fn(&mut Vec<u8>, &[S]),
) -> Result<[Vec<u8>; 3]> {
    for (p, plane) in planes.iter_mut().enumerate() {
        let (width, height) = source.vis[p];
        let size = width * height * bytes_per_sample;
        if plane.len() != size {
            // Do not keep the memory of a larger frame.
            *plane = Vec::new();
        }
        plane.clear();
        plane.try_reserve_exact(size).map_err(|_| DecodeError::OutOfMemory)?;
        for y in 0..height {
            append(plane, &source.row(p, y)[..width]);
        }
    }
    Ok(planes)
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("render_width", &self.render_width)
            .field("render_height", &self.render_height)
            .field("bit_depth", &self.bit_depth)
            .field("chroma_format", &self.chroma_format)
            .field("color_space", &self.color_space)
            .field("color_range", &self.color_range)
            .finish_non_exhaustive()
    }
}
