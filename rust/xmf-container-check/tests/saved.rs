//! Compares our readers with what `ffprobe` found in a few small files. See `README.md`.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use xmf_container_check::{check_saved, Movie};
use xmf_mp4 as _;
use xmf_webm as _;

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
    let known = fs::read_to_string(data.join("known.txt"))
        .unwrap_or_default()
        .replace('\r', "");
    let new = folder.join("known.txt");
    fs::write(&new, &found).unwrap();
    assert!(
        found == known,
        "tests/data/known.txt has:\n{known}\nbut the differences are now, as in {}:\n{found}",
        new.display()
    );
}
