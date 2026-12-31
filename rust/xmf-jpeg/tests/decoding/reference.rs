//! Compares the decoder with libjpeg-turbo, on the files of a directory, then on damaged ones.

#![allow(clippy::cast_possible_truncation, clippy::print_stdout)]

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;

use crate::media::{self, Random, FILES};
use crate::support::{Config, Picture, Reference, Subsampling};

/// The JPEG files of the directory in `JPEG_TEST_FILES`.
fn paths() -> Vec<PathBuf> {
    let directory = env::var_os("JPEG_TEST_FILES").expect("JPEG_TEST_FILES gives the path of a directory");
    let mut files: Vec<_> = fs::read_dir(directory)
        .expect("JPEG_TEST_FILES is a directory")
        .map(|entry| entry.expect("the directory can be read").path())
        .filter(|path| path.extension() == Some(OsStr::new("jpg")))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    files
}

/// The names and the content of the files of the directory, then of the ones of the repository.
fn files() -> impl Iterator<Item = (String, Vec<u8>)> {
    let read = |path: PathBuf| {
        (
            path.display().to_string(),
            fs::read(path).expect("the file can be read"),
        )
    };
    let small = FILES.iter().map(|file| (file.name.to_owned(), file.data.to_vec()));
    paths().into_iter().map(read).chain(small)
}

/// Panics with a short message if the pictures are not the same.
#[track_caller]
fn assert_same(name: &str, ours: Option<&Picture>, reference: Option<&Picture>) {
    if ours == reference {
        return;
    }
    let size = |picture: Option<&Picture>| picture.map(|&(width, height, _)| (width, height));
    assert_eq!(size(ours), size(reference), "{name}");
    if let (Some((width, _, ours)), Some((_, _, reference))) = (ours, reference) {
        let mut pixels = ours.chunks(4).zip(reference.chunks(4));
        let count = pixels.clone().filter(|(ours, reference)| ours != reference).count();
        let first = pixels.position(|(ours, reference)| ours != reference).unwrap_or(0);
        let (x, y) = (first % *width as usize, first / *width as usize);
        panic!(
            "{name}: {count} different pixels, the first one at {x}, {y}: {:?} instead of {:?}",
            &ours[first * 4..first * 4 + 4],
            &reference[first * 4..first * 4 + 4]
        );
    }
}

#[test]
#[ignore = "needs JPEG_REFERENCE_LIBRARY and JPEG_TEST_FILES"]
fn pictures_are_those_of_libjpeg_turbo() {
    let reference = Reference::load();
    for (name, file) in files() {
        let ours = media::decode(&file).ok();
        assert_same(&name, ours.as_ref(), reference.decode(&file).ok().as_ref());
    }
}

#[test]
#[ignore = "needs JPEG_REFERENCE_LIBRARY"]
fn inks_are_those_of_libjpeg_turbo() {
    let reference = Reference::load();
    let mut random = Random::new(5);
    let inks: Vec<u8> = (0..70 * 50 * 4).map(|_| random.below(256) as u8).collect();
    for is_ycck in [false, true] {
        for subsampling in [Subsampling::S444, Subsampling::S420] {
            for quality in [30, 80, 100] {
                let config = Config::new(quality, subsampling);
                let file = reference.encode_cmyk(&inks, 70, 50, is_ycck, &config);
                let ours = media::decode(&file).ok();
                assert_same("inks", ours.as_ref(), reference.decode(&file).ok().as_ref());
            }
        }
    }
}

/// The exceptions are listed in `PORTING.md`.
#[test]
#[ignore = "needs JPEG_REFERENCE_LIBRARY and JPEG_TEST_FILES"]
fn damaged_files_give_what_libjpeg_turbo_gives() {
    let reference = Reference::load();
    let (mut count, mut accepted, mut only_by_reference, mut only_by_us, mut different) = (0, 0, 0, 0, 0);
    for (name, file) in files().filter(|(_, file)| file.len() < 40_000) {
        let mut random = Random::new(file.len() as u32);
        for i in 0..100 {
            let damaged = media::damage(&file, &mut random);
            // Damaged sizes can be large.
            if xmf_jpeg::Decoder::new(&damaged).is_ok_and(|decoder| decoder.width() * decoder.height() > 1 << 22) {
                continue;
            }
            count += 1;
            match (media::decode(&damaged), reference.decode(&damaged)) {
                (Err(_), Err(_)) => {}
                (Ok(ours), Ok(theirs)) => {
                    accepted += 1;
                    if ours != theirs {
                        different += 1;
                        println!("{name} {i}: different");
                    }
                }
                (Err(error), Ok(_)) => {
                    only_by_reference += 1;
                    println!("{name} {i}: {error}");
                }
                (Ok(_), Err(error)) => {
                    only_by_us += 1;
                    println!("{name} {i}: only by us: {error}");
                }
            }
        }
    }
    println!(
        "{count} files, {accepted} accepted by both, {only_by_reference} only by libjpeg-turbo, {only_by_us} only by us, \
         {different} different"
    );
}
