//! The pictures as images of the encoder.

use xmf_h264::{Image, ImagePlane};

use crate::sequence::Planes;

impl Planes {
    pub(crate) fn as_image(&self, width: u32, height: u32) -> Image<'_> {
        let chroma_width = width.div_ceil(2) as usize;
        let plane = |data, stride| ImagePlane { data, stride };
        let planes = [
            plane(&self.luma[..], width as usize),
            plane(&self.chroma[0][..], chroma_width),
            plane(&self.chroma[1][..], chroma_width),
        ];
        Image::new(width, height, planes).expect("valid image")
    }
}
