//! The pictures to encode.

use xmf_vp9::{ChromaFormat, Image, ImagePlane};

use crate::scene;

pub(crate) type Content = fn(usize, usize, usize) -> Vec<u8>;

/// Picture without padding.
pub(crate) struct Picture {
    width: u32,
    height: u32,
    chroma_format: ChromaFormat,
    /// Y, U and V, one after the other.
    samples: Vec<u8>,
}

impl Picture {
    pub(crate) fn new(width: u32, height: u32, time: usize) -> Self {
        Self::with_content(width, height, time, scene::frame)
    }

    /// `content` gives the planes from the width, the height and the time.
    pub(crate) fn with_content(width: u32, height: u32, time: usize, content: Content) -> Self {
        let size = |size: u32| usize::try_from(size).expect("sizes fit in usize");
        Self {
            width,
            height,
            chroma_format: ChromaFormat::I420,
            samples: content(size(width), size(height), time),
        }
    }

    /// Picture in 4:4:4.
    pub(crate) fn colored(width: u32, height: u32, time: usize) -> Self {
        Self {
            chroma_format: ChromaFormat::I444,
            ..Self::with_content(width, height, time, scene::colored_frame)
        }
    }

    pub(crate) fn as_image(&self) -> Image<'_> {
        let size = |size: u32| usize::try_from(size).expect("sizes fit in usize");
        let (width, height) = (size(self.width), size(self.height));
        let (chroma_width, chroma_height) = match self.chroma_format {
            ChromaFormat::I444 => (width, height),
            _ => (width.div_ceil(2), height.div_ceil(2)),
        };
        let (luma, chroma) = self.samples.split_at(width * height);
        let (u, v) = chroma.split_at(chroma_width * chroma_height);
        let plane = |data, stride| ImagePlane { data, stride };
        let planes = [plane(luma, width), plane(u, chroma_width), plane(v, chroma_width)];
        Image::with_chroma_format(self.width, self.height, self.chroma_format, planes).expect("the planes are complete")
    }

    /// Y, U and V, one after the other.
    pub(crate) fn samples(&self) -> &[u8] {
        &self.samples
    }
}
