//! Compares the encoder with libwebp, on the pictures of the files of a directory.

#![allow(clippy::print_stdout)]

use std::ffi::OsStr;
use std::path::PathBuf;
use std::{env, fs};

use xmf_webp::{encode_lossless, LosslessLevel};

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
