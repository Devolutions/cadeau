//! Compares the decoder with libwebp, on the files of a directory, then on damaged ones.

#![allow(clippy::cast_possible_truncation, clippy::print_stdout)]

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;

use crate::media::{self, Random};
use crate::support::{Picture, Reference};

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

/// Panics with a short message if the pictures are not the same.
#[track_caller]
fn assert_same(name: &str, ours: Option<Picture>, reference: Option<Picture>) {
    if ours == reference {
        return;
    }
    let size = |picture: &Option<Picture>| picture.as_ref().map(|&(width, height, _)| (width, height));
    assert_eq!(size(&ours), size(&reference), "{name}");
    if let (Some((width, _, ours)), Some((_, _, reference))) = (ours, reference) {
        let different = |i: &usize| ours[i * 4..i * 4 + 4] != reference[i * 4..i * 4 + 4];
        let pixel = (0..ours.len() / 4).find(different).expect("a pixel is different");
        let count = (0..ours.len() / 4).filter(different).count();
        let (x, y) = (pixel % width as usize, pixel / width as usize);
        panic!(
            "{name}: {count} pixels are different, first ({x}, {y}): {:?} instead of {:?}",
            &ours[pixel * 4..][..4],
            &reference[pixel * 4..][..4]
        );
    }
}

#[test]
#[ignore = "needs WEBP_REFERENCE_LIBRARY and WEBP_TEST_FILES"]
fn pictures_are_those_of_libwebp() {
    let reference = Reference::load();
    for path in files() {
        let file = fs::read(&path).expect("the file can be read");
        assert_same(
            &path.display().to_string(),
            media::decode(&file).ok(),
            reference.decode(&file),
        );
    }
}

/// The exceptions are listed in `PORTING.md`.
#[test]
#[ignore = "needs WEBP_REFERENCE_LIBRARY and WEBP_TEST_FILES"]
fn damaged_files_give_what_libwebp_gives() {
    let reference = Reference::load();
    let (mut count, mut accepted, mut only_by_libwebp, mut only_by_us, mut different) = (0, 0, 0, 0, 0);
    for path in files() {
        let file = fs::read(&path).expect("the file can be read");
        if file.len() > 40_000 {
            continue;
        }
        let mut random = Random::new(file.len() as u32);
        for i in 0..80 {
            let damaged = media::damage(&file, &mut random);
            count += 1;
            match (media::decode(&damaged), reference.decode(&damaged)) {
                (Err(_), None) => {}
                // What goes past the end of its chunk, and transparency whose end is missing.
                (Err(_), Some(_)) => only_by_libwebp += 1,
                (Ok(ours), Some(theirs)) => {
                    accepted += 1;
                    // Coefficients that are too large, and segments without quantizers.
                    if damaged.windows(4).any(|name| name == b"VP8 ") {
                        different += u32::from(ours != theirs);
                    } else {
                        assert_same(&format!("{} {i}", path.display()), Some(ours), Some(theirs));
                    }
                }
                // Partitions that start with a byte that no encoder writes.
                (Ok(_), None) => only_by_us += 1,
            }
        }
    }
    println!(
        "{count} files, {accepted} accepted by both, {only_by_libwebp} only by libwebp, {only_by_us} only by us, \
         {different} different"
    );
    assert!(accepted > count / 4);
    assert!(only_by_libwebp < count / 50);
    assert!(only_by_us < count / 1000);
    assert!(different < accepted / 50);
}
