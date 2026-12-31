//! Tests without another library.

use md5::{Digest, Md5};
use xmf_jpeg::{Decoder, EncodeError, Encoder, HuffmanTables, Quality, Subsampling};

pub(crate) const SUBSAMPLINGS: [Subsampling; 3] = [Subsampling::S444, Subsampling::S422, Subsampling::S420];
pub(crate) const TABLES: [HuffmanTables; 2] = [HuffmanTables::Optimized, HuffmanTables::Standard];

/// Returns a picture with a gradient, a disc, stripes and some noise.
pub(crate) fn picture(width: u32, height: u32, seed: u32) -> Vec<u8> {
    let mut random = seed;
    let mut pixels = Vec::new();
    for y in 0..height {
        for x in 0..width {
            random = random.wrapping_mul(0x915f_77f5).wrapping_add(0x3c6e_f35f);
            let is_disc = x.abs_diff(width / 2).pow(2) + y.abs_diff(height / 2).pow(2) < (width.min(height) / 3).pow(2);
            let color = if is_disc {
                [220, 40 + seed % 100, 30]
            } else if (x + y * seed) % 16 < 3 {
                [0, 0, 0]
            } else {
                [x * 255 / width, y * 255 / height, 128 + (random >> 27)]
            };
            pixels.extend(color.map(|value| u8::try_from(value).expect("a byte")));
            // The transparency is not in the file.
            pixels.push(random.to_le_bytes()[3]);
        }
    }
    pixels
}

fn decode(file: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = Decoder::new(file).expect("a valid file");
    let (width, height) = (decoder.width(), decoder.height());
    let mut pixels = vec![0; (width * height * 4) as usize];
    let stride = width as usize * 4;
    decoder.decode(&mut pixels, stride).expect("a valid file");
    (width, height, pixels)
}

fn mean_error(a: &[u8], b: &[u8]) -> f64 {
    let color = |pixels: &[u8]| -> Vec<u8> { pixels.chunks_exact(4).flat_map(|pixel| pixel[..3].to_vec()).collect() };
    let (a, b) = (color(a), color(b));
    let sum: u64 = a.iter().zip(&b).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    #[allow(clippy::cast_precision_loss)]
    let mean = sum as f64 / a.len() as f64;
    mean
}

#[test]
fn pictures_of_all_sizes_come_back() {
    for width in 1..=34 {
        for height in [1, 2, 7, 8, 9, 15, 16, 17, 31, 33] {
            let pixels = picture(width, height, width);
            for tables in TABLES {
                let encoder = Encoder::new(Quality::HIGHEST).huffman_tables(tables);
                let file = encoder
                    .encode(&pixels, width as usize * 4, width, height)
                    .expect("a file");
                let decoded = decode(&file);
                assert_eq!((decoded.0, decoded.1), (width, height));
                assert!(mean_error(&decoded.2, &pixels) < 1.0);
            }
        }
    }
}

#[test]
fn quality_and_colors_change_the_size() {
    let (width, height) = (160, 120);
    let pixels = picture(width, height, 5);
    let len = |encoder: Encoder| encoder.encode(&pixels, 160 * 4, width, height).expect("a file").len();
    let encoder = |quality| Encoder::new(Quality::new(quality).expect("a valid quality"));
    let lens: Vec<usize> = [0, 10, 50, 89, 90, 100].map(|quality| len(encoder(quality))).to_vec();
    assert!(lens.windows(2).all(|lens| lens[0] < lens[1]), "{lens:?}");
    assert_eq!(len(encoder(89)), len(encoder(89).subsampling(Subsampling::S420)));
    assert_eq!(len(encoder(90)), len(encoder(90).subsampling(Subsampling::S444)));
    for quality in [0, 50, 100] {
        let lens = SUBSAMPLINGS.map(|subsampling| len(encoder(quality).subsampling(subsampling)));
        assert!(lens[0] > lens[1] && lens[1] > lens[2]);
        assert!(len(encoder(quality)) < len(encoder(quality).huffman_tables(HuffmanTables::Standard)));
    }
    assert_eq!(Quality::new(101), None);
}

#[test]
fn rows_can_be_far_apart() {
    let (width, height) = (21, 18);
    let pixels = picture(width, height, 3);
    let encoder = Encoder::new(Quality::default());
    let file = encoder.encode(&pixels, 21 * 4, width, height).expect("a file");
    let mut spaced = vec![77; 17 * 100 + 21 * 4];
    for (out, row) in spaced.chunks_mut(100).zip(pixels.chunks_exact(21 * 4)) {
        out[..21 * 4].copy_from_slice(row);
    }
    assert_eq!(encoder.encode(&spaced, 100, width, height), Ok(file));
    for (len, stride) in [
        (spaced.len() - 1, 100),
        (spaced.len(), 21 * 4 - 1),
        (0, 100),
        (spaced.len(), usize::MAX),
    ] {
        let result = encoder.encode(&spaced[..len], stride, width, height);
        assert_eq!(result, Err(EncodeError::BufferTooShort));
    }
}

#[test]
fn sizes_are_limited() {
    let encoder = Encoder::new(Quality::LOWEST);
    let pixels = vec![9; 65501 * 4];
    for (width, height) in [(0, 1), (1, 0), (65501, 1), (1, 65501), (u32::MAX, u32::MAX)] {
        assert_eq!(encoder.encode(&pixels, 4, width, height), Err(EncodeError::InvalidSize));
    }
    for (width, height) in [(65500, 1), (1, 65500)] {
        let file = encoder
            .encode(&pixels, width as usize * 4, width, height)
            .expect("a file");
        let decoded = decode(&file);
        assert_eq!((decoded.0, decoded.1), (width, height));
        assert!(decoded.2.chunks_exact(4).all(|pixel| pixel[0].abs_diff(9) < 16));
    }
}

#[test]
fn files_do_not_change() {
    // The tests of `reference` check that these files are those of libjpeg-turbo.
    let (width, height) = (83, 61);
    let pixels = picture(width, height, 7);
    let mut md5s = Vec::new();
    for (quality, tables) in [
        (20, HuffmanTables::Optimized),
        (75, HuffmanTables::Standard),
        (95, HuffmanTables::Optimized),
    ] {
        for subsampling in SUBSAMPLINGS {
            let encoder = Encoder::new(Quality::new(quality).expect("a valid quality"));
            let encoder = encoder.subsampling(subsampling).huffman_tables(tables);
            let file = encoder.encode(&pixels, 83 * 4, width, height).expect("a file");
            md5s.push(format!("{:x}", Md5::digest(&file)));
        }
    }
    assert_eq!(
        md5s,
        [
            "0bfe10fc8d8b4f1f875f0ecdc63e99e3",
            "adf9a44e2193f952c1998318cb7aa30e",
            "7efaba9634d20d1d257304c0b7fff667",
            "53335d599c817bbf2baddf28bf484564",
            "b3eb956873b5784436f260d1d5ee6e04",
            "5e9676cc9e08cd33dd2f09938fbe1134",
            "602261bc1df509ce43b3c9e5ee0f8438",
            "459450531c9cee8a79a3b91e40c7aba9",
            "796d2f54f328f0906eb6154a1ee9535e"
        ]
    );
}
