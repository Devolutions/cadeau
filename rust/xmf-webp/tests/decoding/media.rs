//! Test files.

use xmf_webp::{Compression, DecodeError, Decoder};

/// A picture of 83x61 pixels.
pub(crate) struct File {
    pub(crate) name: &'static str,
    pub(crate) data: &'static [u8],
    pub(crate) compression: Compression,
    pub(crate) has_alpha: bool,
    /// MD5 of the pixels that libwebp gives.
    pub(crate) md5: &'static str,
}

impl File {
    /// The chunks of the picture, without what an extended file has before them.
    pub(crate) fn chunks(&self) -> &[u8] {
        match self.data[12..].strip_prefix(b"VP8X") {
            Some(rest) => &rest[4 + 10..],
            None => &self.data[12..],
        }
    }
}

macro_rules! file {
    ($name:literal, $compression:ident, $has_alpha:literal, $md5:literal) => {
        File {
            name: $name,
            data: include_bytes!(concat!("../data/", $name, ".webp")),
            compression: Compression::$compression,
            has_alpha: $has_alpha,
            md5: $md5,
        }
    };
}

pub(crate) const FILES: [File; 6] = [
    file!("lossless", Lossless, true, "4aae7d6f2e4e1fff6808a8a05537906a"),
    file!("lossless-opaque", Lossless, false, "3a129d0f3bd03204cf28869330f66ceb"),
    file!("palette", Lossless, false, "c3288253060264bd0c9f698d52b44dbf"),
    file!("lossy", Lossy, false, "83a392a6112f3b711c1a403df9f1bd54"),
    file!("lossy-alpha", Lossy, true, "f93749260553533c863b181e648a6c3f"),
    file!("simple-filter", Lossy, true, "5a5a80078583d92ef31617069d4ea01e"),
];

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

/// Decodes a file into rows without space between them.
pub(crate) fn decode(file: &[u8]) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    let decoder = Decoder::new(file)?;
    let (width, height) = (decoder.width(), decoder.height());
    let mut pixels = vec![0; width as usize * height as usize * 4];
    decoder.decode(&mut pixels, width as usize * 4)?;
    Ok((width, height, pixels))
}

/// Changes a few bytes of a file.
pub(crate) fn damage(file: &[u8], random: &mut Random) -> Vec<u8> {
    let mut file = file.to_vec();
    for _ in 0..=random.below(3) {
        // The first bytes have more effect than the others.
        let end = if random.below(2) == 0 {
            file.len().min(120)
        } else {
            file.len()
        };
        // The size of the file does not change, so that the damage is not only in the container.
        let position = 12 + random.below(end - 12);
        file[position] ^= 1 << random.below(8);
    }
    file
}
