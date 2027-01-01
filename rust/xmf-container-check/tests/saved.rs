//! Compares our readers with what `ffprobe` found in a few small files. See `README.md`.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

#[cfg(feature = "recorder")]
use cadeau as _;
use xmf_aes as _;
use xmf_color as _;
use xmf_container_check::{check_saved, check_saved_writers, Movie};
use xmf_media as _;
use xmf_mp4 as _;
use xmf_sign as _;
use xmf_webm as _;

/// Compares the differences with those of a file, and writes the new list next to the other files of the tests.
fn assert_known(found: &str, known: &Path, folder: &Path) {
    let name = known.file_name().unwrap();
    let text = fs::read_to_string(known).unwrap_or_default().replace('\r', "");
    let new = folder.join(name);
    fs::write(&new, found).unwrap();
    assert!(
        found == text,
        "{} has:\n{text}\nbut the differences are now, as in {}:\n{found}",
        known.display(),
        new.display()
    );
}

#[test]
fn the_writers_have_the_known_differences() {
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/recordings");
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("writers");
    fs::create_dir_all(&folder).unwrap();
    let mut found = Vec::new();
    for name in [
        "vp8-small-webm.mkv",
        "vp9-small-webm.mkv",
        "av1-small-webm.mkv",
        "h264-small.mp4",
        "vp9-small-secret-webm.mkv",
    ] {
        found.extend(check_saved_writers(&data.join(name), &folder).unwrap());
    }
    found.push(String::new());
    assert_known(&found.join("\n"), &data.join("known.txt"), &folder);
}

#[test]
fn the_differences_are_the_known_ones() {
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let mut names: Vec<String> = fs::read_dir(&data)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter_map(|name| name.strip_suffix(".txt").map(str::to_owned))
        .filter(|name| name != "known")
        .collect();
    names.sort();
    assert!(names.len() >= 7, "files are missing");
    let mut found = String::new();
    for name in names {
        let text = fs::read_to_string(data.join(format!("{name}.txt"))).unwrap();
        let expected = Movie::parse(&text).unwrap();
        for line in check_saved(&data.join(&name), &expected, folder).unwrap() {
            found.push_str(&format!("{name}\t{line}\n"));
        }
    }
    assert_known(&found, &data.join("known.txt"), folder);
}
