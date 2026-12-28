//! Compares the frames with those of libvpx, from their MD5.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::{env, fs, thread};

use crate::media::{decoder, fixture_path, frame_md5, read_packets, FIXTURES};

/// Checks a stream against its `.md5` or `.res` file. Returns the first difference.
fn check(path: &Path, threads: usize) -> Result<(), String> {
    let mut decoder = decoder(threads);
    let mut md5s = Vec::new();
    let mut results = Vec::new();
    for packet in read_packets(path) {
        results.push(decoder.decode(&packet));
        md5s.extend(decoder.next_frame().map(frame_md5));
    }

    let side_file = |extension| fs::read_to_string(format!("{}.{extension}", path.display()));
    if let Ok(expected) = side_file("res") {
        // Each line has the error code of libvpx for a packet, 0 on success. The file may be shorter.
        let mut codes = expected.split_whitespace();
        let different = results
            .iter()
            .position(|result| codes.next().is_some_and(|code| (code == "0") != result.is_ok()));
        return match different {
            Some(index) => Err(format!("packet {index} gives {:?}", results[index])),
            None => Ok(()),
        };
    }

    if let Some(error) = results.into_iter().find_map(Result::err) {
        return Err(format!("decoding fails: {error}"));
    }
    let expected = side_file("md5").map_err(|error| format!("no .md5 file: {error}"))?;
    let expected: Vec<&str> = expected
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    if md5s.len() != expected.len() {
        return Err(format!("{} frames instead of {}", md5s.len(), expected.len()));
    }
    match md5s.iter().zip(expected).position(|(md5, expected)| md5 != expected) {
        Some(index) => Err(format!("frame {index} differs")),
        None => Ok(()),
    }
}

#[test]
fn fixtures_decode_like_libvpx() {
    for name in FIXTURES {
        for threads in [0, 1, 4] {
            assert_eq!(check(&fixture_path(name), threads), Ok(()), "{name}, {threads} threads");
        }
    }
}

/// Whether the file is a VP9 stream with known results.
fn is_test_vector(path: &Path) -> bool {
    let has_side_file = |extension| Path::new(&format!("{}.{extension}", path.display())).exists();
    let data = fs::read(path).expect("the file is readable");
    // Some invalid files are VP8.
    let is_vp8 = data.starts_with(b"DKIF") && data.get(8..12) == Some(b"VP80");
    // libvpx only checks this one with 3 threads, and then accepts an error for any packet.
    let is_thread_dependent = path.ends_with("invalid-crbug-1558.ivf");
    (has_side_file("md5") || has_side_file("res")) && !is_vp8 && !is_thread_dependent
}

#[test]
#[ignore = "needs XMF_VP9_VECTORS"]
fn test_vectors_decode_like_libvpx() {
    let folder = env::var_os("XMF_VP9_VECTORS").expect("XMF_VP9_VECTORS is set");
    let vectors: Vec<PathBuf> = fs::read_dir(folder)
        .expect("XMF_VP9_VECTORS is a folder")
        .map(|entry| entry.expect("the folder is readable").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "webm" || extension == "ivf")
        })
        .filter(|path| is_test_vector(path))
        .collect();
    assert!(!vectors.is_empty(), "no test vector in XMF_VP9_VECTORS");

    let next = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..thread::available_parallelism().map_or(1, |count| count.get().div_ceil(2)) {
            scope.spawn(|| {
                while let Some(path) = vectors.get(next.fetch_add(1, Ordering::Relaxed)) {
                    for threads in [1, 4] {
                        if let Err(failure) = check(path, threads) {
                            let failure = format!("{}, {threads} threads: {failure}", path.display());
                            failures.lock().expect("no thread panics").push(failure);
                        }
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().expect("no thread panicked");
    assert!(
        failures.is_empty(),
        "{} of {}: {failures:#?}",
        failures.len(),
        vectors.len()
    );
}
