//! Test files.

use xmf_avif::{DecodeError, Decoder};

pub(crate) const WIDTH: u32 = 83;
pub(crate) const HEIGHT: u32 = 61;

pub(crate) struct File {
    pub(crate) name: &'static str,
    pub(crate) data: &'static [u8],
    pub(crate) has_alpha: bool,
    /// Largest mean difference with the original picture.
    pub(crate) loss: f64,
    /// MD5 of the pixels, which were compared with those of libavif, and with the exact values.
    pub(crate) md5: &'static str,
}

impl File {
    /// The frame of a file that has only one.
    pub(crate) fn frame(&self) -> &'static [u8] {
        let start = self.data.windows(4).position(|name| name == b"mdat");
        &self.data[start.expect("the file has a frame") + 4..]
    }
}

macro_rules! file {
    ($name:literal, $has_alpha:literal, $loss:literal, $md5:literal) => {
        File {
            name: $name,
            data: include_bytes!(concat!("../data/", $name, ".avif")),
            has_alpha: $has_alpha,
            loss: $loss,
            md5: $md5,
        }
    };
}

pub(crate) const RGB: File = file!("rgb", false, 0.0, "22a64a0446eaf6d904131d92ec7d41e0");
pub(crate) const I420: File = file!("i420", false, 5.0, "0538cf5592575d7415b1f4d6ff8a28cb");
pub(crate) const I420_10BIT: File = file!("i420-10bit", false, 5.0, "7c6d2fe4dc8953fd24eb7e9fcda8cff3");
pub(crate) const GRAY: File = file!("gray", false, 100.0, "241ab4aaef0a9f34ae5f1118f0b67107");
pub(crate) const FILES: [File; 7] = [
    RGB,
    I420,
    I420_10BIT,
    GRAY,
    file!("i444-alpha", true, 5.0, "856d0ed516206e643d6d9637896e7866"),
    file!("premultiplied", true, 5.0, "19793181f9195d36145adab90ca51f32"),
    file!("animated", false, 9.0, "951e3c0448e31be1ecde3ecabcdd993d"),
];

/// Size and pixels of a picture.
pub(crate) type Picture = (u32, u32, Vec<u8>);

/// Decodes a file into rows without space between them.
pub(crate) fn decode(file: &[u8]) -> Result<Picture, DecodeError> {
    let decoder = Decoder::new(file)?;
    let (width, height) = (decoder.width(), decoder.height());
    let mut pixels = vec![0; width as usize * height as usize * 4];
    decoder.decode(&mut pixels, width as usize * 4)?;
    Ok((width, height, pixels))
}

/// Makes a picture whose pixels are those that `source` gives, or empty.
pub(crate) fn picture(width: u32, height: u32, source: impl Fn(u32, u32) -> [u8; 4]) -> Picture {
    let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    (width, height, pixels.flat_map(|(x, y)| source(x, y)).collect())
}

pub(crate) fn pixel((width, _, pixels): &Picture, x: u32, y: u32) -> [u8; 4] {
    let start = (y * width + x) as usize * 4;
    pixels[start..start + 4].try_into().expect("four bytes")
}

/// Numbers that are always the same ones.
pub(crate) struct Random(u32);

impl Random {
    pub(crate) fn new(seed: u32) -> Self {
        Self(seed)
    }

    /// Returns a number less than `end`.
    pub(crate) fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_mul(0x915f_77f5).wrapping_add(0x3c6e_f35f);
        ((u64::from(self.0) * end as u64) >> 32) as usize
    }
}
