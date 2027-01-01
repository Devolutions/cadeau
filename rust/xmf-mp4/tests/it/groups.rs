//! Tests of files that have very many groups of samples. They must take a time in proportion to their size.

use std::io::Cursor;
use std::time::{Duration, Instant};

use xmf_mp4::file::{Encryption, Layout, MediaKind, Reader};

use crate::foreign::{ints, make_box};
use crate::protection::{movie, FIRST};
use crate::reader::read;

const KEY_ID: [u8; 16] = [0xA1; 16];

/// Much more than what is needed on a slow computer. The square of these sizes takes far longer.
const MAX_TIME: Duration = Duration::from_secs(60);

/// Returns a file in fragments with a video, and the ID of its track.
fn video(is_encrypted: bool) -> (Vec<u8>, u32) {
    let mut movie = movie();
    movie.retain_tracks(|track| track.kind == MediaKind::Video);
    if is_encrypted {
        movie.encrypt(Encryption::cenc(KEY_ID, 7), FIRST);
    }
    let layout = Layout::Fragments {
        min_duration_ns: 1 << 50,
    };
    let file = movie.write(Vec::new(), layout).expect("a vector does not fail");
    let id = read(file.clone()).tracks()[0].id;
    (file, id)
}

/// Makes a fragment whose samples have a byte each.
fn fragment(track: u32, sample_count: u32, boxes: &[Vec<u8>]) -> Vec<u8> {
    const FLAGS: u32 = 0x2_0000 | 0x10 | 0x8; // The positions start at the fragment, with a size and a duration.
    let header = make_box(b"tfhd", &[&ints(&[FLAGS, track, 40, 1])]);
    let samples = make_box(b"trun", &[&ints(&[1, sample_count, 0])]);
    make_box(b"moof", &[&make_box(b"traf", &[&header, &samples, &boxes.concat()])])
}

/// Makes descriptions of one byte.
fn descriptions(kind: &[u8; 4], count: u32) -> Vec<u8> {
    let bytes: Vec<u8> = (1..=250).cycle().take(count as usize).collect();
    make_box(b"sgpd", &[&ints(&[1 << 24]), kind, &ints(&[1, count]), &bytes])
}

fn quickly<T>(action: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = action();
    assert!(start.elapsed() < MAX_TIME, "{:?}", start.elapsed());
    result
}

#[test]
fn many_descriptions_and_fragments_are_read() {
    let (mut file, id) = video(true);
    let count = read(file.clone()).tracks()[0].packet_count();
    let encryption = make_box(b"senc", &[&ints(&[0, 1]), &[5; 8]]);
    let mut boxes = vec![descriptions(b"seig", 1 << 16); 8];
    boxes.push(encryption.clone());
    file.extend(fragment(id, 1, &boxes));
    let next = fragment(id, 1, &[encryption]);
    file.extend(next.repeat(10_000));
    let reader = quickly(|| Reader::new(Cursor::new(file)).expect("valid file"));
    assert_eq!(reader.tracks()[0].packet_count(), count + 10_001);
    assert_eq!(reader.key_ids(), [KEY_ID]);
}

#[test]
fn many_types_are_read() {
    let (mut file, id) = video(false);
    let count = read(file.clone()).tracks()[0].packet_count();
    let of_type = |number: u32| make_box(b"sbgp", &[&ints(&[1 << 24]), b"abcd", &ints(&[number, 0])]);
    let mut boxes: Vec<_> = (0..60_000).map(of_type).collect();
    boxes.extend((0..60_000u32).map(|number| descriptions(&number.to_be_bytes(), 1)));
    file.extend(fragment(id, 1, &boxes));
    let reader = quickly(|| Reader::new(Cursor::new(file)).expect("valid file"));
    assert_eq!(reader.tracks()[0].packet_count(), count + 1);
}

#[test]
fn many_runs_are_written_in_fragments() {
    const COUNT: u32 = 60_000;

    let (mut file, id) = video(false);
    let runs: Vec<u32> = (0..COUNT).flat_map(|number| [1, 1 + number % 2]).collect();
    let runs = make_box(b"sbgp", &[&ints(&[0]), b"abcd", &ints(&[COUNT]), &ints(&runs)]);
    file.extend(fragment(id, COUNT, &[descriptions(b"abcd", 2), runs]));
    let mut movie = read(file).into_movie();
    let fragments = Layout::Fragments { min_duration_ns: 0 };
    let copy = quickly(|| movie.write(Vec::new(), fragments).expect("a vector does not fail"));

    // The groups are the same when they are together again.
    let groups = |file: Vec<u8>| {
        let start = file
            .windows(4)
            .position(|kind| kind == b"sbgp")
            .expect("there are groups")
            - 4;
        let len = u32::from_be_bytes(file[start..start + 4].try_into().expect("four bytes"));
        file[start..start + len as usize].to_vec()
    };
    let whole = movie
        .write(Vec::new(), Layout::IndexFirst)
        .expect("a vector does not fail");
    let again = read(copy).into_movie().write(Vec::new(), Layout::IndexFirst);
    let (whole, again) = (groups(whole), groups(again.expect("a vector does not fail")));
    assert!(whole.len() > 8 * COUNT as usize && whole == again);
}
