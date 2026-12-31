//! Test files.

use xmf_jpeg::{DecodeError, Decoder};

/// A picture of 83x61 pixels.
pub(crate) struct File {
    pub(crate) name: &'static str,
    pub(crate) data: &'static [u8],
    /// MD5 of the pixels that libjpeg-turbo gives.
    pub(crate) md5: &'static str,
}

macro_rules! file {
    ($name:literal, $md5:literal) => {
        File {
            name: $name,
            data: include_bytes!(concat!("../data/", $name, ".jpg")),
            md5: $md5,
        }
    };
}

pub(crate) const FILES: [File; 13] = [
    file!("gray", "b01f568b7142514976f6a383f4bee43f"),
    file!("420", "55ae2427a519d2b5246e5c1d2599cd98"),
    // The next one has restart markers.
    file!("422", "d2a954dd70a4de352c3ff97897976e91"),
    file!("440", "5f308df43242f7dce0a8d21b14f2e2e7"),
    file!("444", "3d239ecabfc563e4062ea582725d3cbd"),
    file!("411", "754d77133a85b8c2ac724882cb08fc62"),
    file!("rgb", "ca6aba46d50b2c0776e1fd44f57f8f2b"),
    file!("cmyk", "53f4d41180dbfc2cd1bb27ad570051b8"),
    file!("ycck", "7596e7cb0d6b4f0336f70e9c0c9b12cd"),
    // Not progressive, but the components are not all in the same scan.
    file!("scans", "55ae2427a519d2b5246e5c1d2599cd98"),
    file!("progressive", "b1526a82f79ed54fc92414a4ffb28de0"),
    // Progressive, without the last scans.
    file!("partial", "dda315d179fe243c48eb8a011501a60d"),
    file!("averages", "d17e35dfbd2aaba88a9d1953f630106e"),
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
    let mut pixels = Vec::new();
    decoder.decode_into(&mut Growing(&mut pixels), width as usize * 4)?;
    Ok((width, height, pixels))
}

/// Memory that is not as large as the picture when the file is damaged.
struct Growing<'a>(&'a mut Vec<u8>);

impl xmf_jpeg::PixelBuffer for Growing<'_> {
    fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
        if len > self.0.len() {
            self.0.resize(len, 0);
        }
        &mut self.0[..len]
    }
}

/// Changes a few bytes of a file.
pub(crate) fn damage(file: &[u8], random: &mut Random) -> Vec<u8> {
    let mut file = file.to_vec();
    for _ in 0..=random.below(3) {
        let position = random.below(file.len());
        file[position] ^= 1 << random.below(8);
    }
    file
}
