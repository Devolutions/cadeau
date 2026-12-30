//! Compares the frames with those of other decoders, from their MD5.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::{env, fs, iter, thread};

use xmf_av1::{ChromaFormat, Frame};

use crate::media::{decoder, fixture_path, frame_md5, md5_of, read_packets, FIXTURES};

/// MD5 of a monochrome frame in the libaom test vectors: with chroma planes that have the middle value.
fn md5_with_grey_planes(frame: &Frame) -> String {
    let width = usize::try_from(frame.width().div_ceil(2)).expect("small width");
    let height = usize::try_from(frame.height().div_ceil(2)).expect("small height");
    let row: Vec<u8> = if frame.bit_depth() == 8 {
        vec![128; width]
    } else {
        512u16.to_ne_bytes().repeat(width)
    };
    let planes = frame.planes();
    md5_of(planes[0].rows().chain(iter::repeat(row.as_slice()).take(2 * height)))
}

/// Checks a stream against its `.md5` file. Returns the first difference.
fn check(path: &Path, threads: usize) -> Result<(), String> {
    let expected = fs::read_to_string(format!("{}.md5", path.display())).map_err(|error| error.to_string())?;
    let mut expected = expected.lines().filter_map(|line| line.split_whitespace().next());
    let mut decoder = decoder(threads);
    for (index, packet) in read_packets(path).iter().enumerate() {
        decoder
            .decode(packet)
            .map_err(|error| format!("packet {index}: {error}"))?;
        let Some(frame) = decoder.next_frame() else { continue };
        let md5 = expected.next().ok_or("too many frames")?;
        let is_same = frame_md5(frame) == md5
            || frame.chroma_format() == ChromaFormat::Monochrome && md5_with_grey_planes(frame) == md5;
        if !is_same {
            return Err(format!("the frame of packet {index} differs"));
        }
    }
    match expected.count() {
        0 => Ok(()),
        count => Err(format!("{count} missing frames")),
    }
}

#[test]
fn fixtures_decode_like_dav1d() {
    for name in FIXTURES {
        for threads in [0, 1, 4] {
            assert_eq!(check(&fixture_path(name), threads), Ok(()), "{name}, {threads} threads");
        }
    }
}

#[test]
#[ignore = "needs XMF_AV1_VECTORS"]
fn test_vectors_decode_like_libaom() {
    let folder = env::var_os("XMF_AV1_VECTORS").expect("XMF_AV1_VECTORS is set");
    let vectors: Vec<PathBuf> = fs::read_dir(folder)
        .expect("XMF_AV1_VECTORS is a folder")
        .map(|entry| entry.expect("the folder is readable").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "ivf"))
        .collect();
    assert!(!vectors.is_empty(), "no test vector in XMF_AV1_VECTORS");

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
