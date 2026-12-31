//! Compares the encoder with libwebp, on the pictures of the files of a directory.

#![allow(clippy::print_stdout)]

use std::ffi::OsStr;
use std::path::PathBuf;
use std::{env, fs};

use xmf_webp::{encode_lossless, encode_lossy, Decoder, LosslessLevel, LossyQuality};

use crate::pictures::{draw, Random, STYLES};
use crate::support::{Config, Reference};

/// The WebP files of the directory in `WEBP_TEST_FILES`.
fn files() -> Vec<PathBuf> {
    let directory = env::var_os("WEBP_TEST_FILES").expect("WEBP_TEST_FILES gives the path of a directory");
    let mut files: Vec<_> = fs::read_dir(directory)
        .expect("WEBP_TEST_FILES is a directory")
        .map(|entry| entry.expect("the directory can be read").path())
        .filter(|path| path.extension() == Some(OsStr::new("webp")))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    files
}

/// The settings of `cwebp -z` with `-exact`.
fn lossless_config(reference: &Reference, level: usize) -> Config {
    const LEVELS: [(i32, f32); 10] = [
        (0, 0.0),
        (1, 20.0),
        (2, 25.0),
        (3, 30.0),
        (3, 50.0),
        (4, 50.0),
        (4, 75.0),
        (4, 90.0),
        (5, 90.0),
        (6, 100.0),
    ];
    let (method, quality) = LEVELS[level];
    Config {
        lossless: 1,
        method,
        exact: 1,
        ..reference.config(quality)
    }
}

/// Compares files of the same picture. Returns whether they are the same ones, and prints how they are different.
fn is_same_file(reference: &Reference, name: &str, pixels: &[u8], (width, height): (u32, u32), level: u8) -> bool {
    let theirs = reference.encode(pixels, width, height, &lossless_config(reference, usize::from(level)));
    let level = LosslessLevel::new(level).expect("the level is valid");
    let ours = encode_lossless(pixels, width as usize * 4, width, height, level).expect("the picture is valid");
    let is_lossless = reference.decode(&ours).is_some_and(|(_, _, decoded)| decoded == pixels);
    let is_same = ours == theirs && is_lossless;
    if !is_same {
        println!(
            "{name} {width}x{height}, {level:?}: {} bytes instead of {}, lossless: {is_lossless}",
            ours.len(),
            theirs.len(),
        );
    }
    is_same
}

/// `WEBP_TEST_LEVELS` can have the levels to test.
fn levels() -> Vec<u8> {
    let levels = env::var("WEBP_TEST_LEVELS").unwrap_or_else(|_| "0123456789".to_owned());
    levels.bytes().map(|level| level - b'0').collect()
}

/// Returns the compressed transparency of a file.
fn alpha_chunk(file: &[u8]) -> Option<&[u8]> {
    let mut rest = &file[12..];
    while let [a, b, c, d, len @ ..] = rest {
        let (len, data) = len.split_at(4);
        let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
        if [*a, *b, *c, *d] == *b"ALPH" {
            return Some(&data[..len]);
        }
        rest = &data[len.next_multiple_of(2)..];
    }
    None
}

/// Sum of the squared differences between the visible components.
fn error(a: &[u8], b: &[u8]) -> u64 {
    let pixels = a.chunks(4).zip(b.chunks(4)).filter(|(a, _)| a[3] > 0);
    pixels
        .flat_map(|(a, b)| a[..3].iter().zip(b))
        .map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2))
        .sum()
}

/// Compares the lossy files of a picture. Returns the sizes and the errors, first of libwebp.
fn compare_lossy(reference: &Reference, name: &str, pixels: &[u8], (width, height): (u32, u32)) -> [(usize, u64); 2] {
    let theirs = reference.encode(pixels, width, height, &reference.config(75.0));
    let ours = encode_lossy(pixels, width as usize * 4, width, height, LossyQuality::default()).expect(name);
    assert!(alpha_chunk(&ours) == alpha_chunk(&theirs), "{name}");
    let mut result = vec![0; pixels.len()];
    let file = Decoder::new(&ours).expect(name);
    file.decode(&mut result, width as usize * 4).expect(name);
    assert!(reference.decode(&ours) == Some((width, height, result)), "{name}");
    [theirs, ours].map(|file| {
        let (_, _, decoded) = reference.decode(&file).expect(name);
        (file.len(), error(pixels, &decoded))
    })
}

#[test]
#[ignore = "needs WEBP_REFERENCE_LIBRARY and WEBP_TEST_FILES"]
fn lossy_files_are_close_to_those_of_libwebp() {
    let reference = Reference::load();
    let mut totals = [(0, 0); 2];
    for path in files() {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let Some((width, height, pixels)) = reference.decode(&fs::read(&path).expect("the file can be read")) else {
            continue;
        };
        for (total, (len, error)) in totals
            .iter_mut()
            .zip(compare_lossy(&reference, &name, &pixels, (width, height)))
        {
            *total = (total.0 + len, total.1 + error);
        }
    }
    println!("sizes and errors: {totals:?}");
    let [theirs, ours] = totals;
    assert!(ours.0 < theirs.0 * 5 / 4 && ours.1 < theirs.1 * 5 / 4);
}

#[test]
#[ignore = "needs WEBP_REFERENCE_LIBRARY"]
fn libwebp_reads_lossy_files_of_drawings() {
    let reference = Reference::load();
    let mut random = Random::new(9);
    for seed in 0..40 {
        for style in STYLES {
            let (width, height) = (1 + random.below(150), 1 + random.below(150));
            let mut pixels = draw(style, width, height, seed);
            if seed % 2 == 1 {
                // Transparency that needs filters.
                for (i, pixel) in (0..).zip(pixels.chunks_mut(4)) {
                    pixel[3] = ((i % width) * (seed % 5) + i / width * (seed % 3) + random.below(seed)) as u8;
                }
            }
            compare_lossy(&reference, &format!("{style:?}, seed {seed}"), &pixels, (width, height));
        }
    }
}

#[test]
#[ignore = "needs WEBP_REFERENCE_LIBRARY and WEBP_TEST_FILES"]
fn lossless_files_are_those_of_libwebp() {
    let reference = Reference::load();
    let (mut count, mut different) = (0, 0);
    for path in files() {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let Some((width, height, pixels)) = reference.decode(&fs::read(&path).expect("the file can be read")) else {
            continue;
        };
        for level in levels() {
            count += 1;
            different += u32::from(!is_same_file(&reference, &name, &pixels, (width, height), level));
        }
    }
    println!("{count} files, {different} different");
    assert!(count > 0 && different == 0);
}

#[test]
#[ignore = "needs WEBP_REFERENCE_LIBRARY"]
fn lossless_files_of_drawings_are_those_of_libwebp() {
    let reference = Reference::load();
    let mut random = Random::new(5);
    let (mut count, mut different) = (0, 0);
    for seed in 0..12 {
        for style in STYLES {
            // Sizes of all magnitudes.
            let mut size = || {
                let bits = 1 + random.below(9);
                1 + random.below(1 << bits)
            };
            let (width, height) = (size(), size());
            let pixels = draw(style, width, height, seed);
            for level in levels() {
                count += 1;
                let name = format!("{style:?}, seed {seed},");
                different += u32::from(!is_same_file(&reference, &name, &pixels, (width, height), level));
            }
        }
    }
    println!("{count} files, {different} different");
    assert_eq!(different, 0);
}
