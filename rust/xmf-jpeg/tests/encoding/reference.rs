//! Compares the files with those of libjpeg-turbo.

use xmf_jpeg::{Encoder, HuffmanTables, Quality, Subsampling};

use crate::files::{picture, SUBSAMPLINGS, TABLES};
use crate::support::{self, Config, Reference};

fn check(reference: &Reference, pixels: &[u8], width: u32, height: u32, qualities: &[u8]) {
    for &quality in qualities {
        for subsampling in SUBSAMPLINGS {
            for tables in TABLES {
                let mut config = Config::new(
                    quality.max(1).into(), // The library `turbojpeg` has no quality 0, which is the same.
                    match subsampling {
                        Subsampling::S444 => support::Subsampling::S444,
                        Subsampling::S422 => support::Subsampling::S422,
                        Subsampling::S420 => support::Subsampling::S420,
                    },
                );
                config.optimize = tables == HuffmanTables::Optimized;
                let expected = reference.encode(pixels, width, height, &config);
                let file = Encoder::new(Quality::new(quality).expect("a valid quality"))
                    .subsampling(subsampling)
                    .huffman_tables(tables)
                    .encode(pixels, width as usize * 4, width, height)
                    .expect("a file");
                assert!(
                    file == expected,
                    "{width}x{height} {quality} {subsampling:?} {tables:?}"
                );
            }
        }
    }
}

#[test]
#[ignore = "needs libjpeg-turbo"]
fn files_of_all_sizes_are_those_of_libjpeg_turbo() {
    let reference = Reference::load();
    for width in 1..=70 {
        for height in 1..=35 {
            check(
                &reference,
                &picture(width, height, width + height),
                width,
                height,
                &[60, 95],
            );
        }
    }
}

#[test]
#[ignore = "needs libjpeg-turbo"]
fn files_of_all_qualities_are_those_of_libjpeg_turbo() {
    let reference = Reference::load();
    let qualities: Vec<u8> = (0..=100).collect();
    // The picture of `files_do_not_change`.
    check(&reference, &picture(83, 61, 7), 83, 61, &qualities);
    let (width, height) = (203, 150);
    check(&reference, &picture(width, height, 9), width, height, &qualities);

    // Noise, and pixels that are as different as possible.
    let mut random = 1u32;
    for mask in [0xff, 0x80, 0] {
        let pixels: Vec<u8> = (0..width * height * 4)
            .map(|_| {
                random = random.wrapping_mul(0x915f_77f5).wrapping_add(0x3c6e_f35f);
                let byte = random.to_le_bytes()[3];
                if mask == 0x80 {
                    255 * (byte >> 7)
                } else {
                    byte & mask
                }
            })
            .collect();
        check(&reference, &pixels, width, height, &qualities);
    }
}
