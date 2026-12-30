//! Checks the file at each step of its finalization.

use std::io::Cursor;

use xmf_mp4::{Muxer, Recording};

use crate::boxes::File;
use crate::outputs::{Journal, Step};
use crate::streams::{check_samples, header, small_frames, write_all, TestFrame, MS};

const END_MS: u64 = 4000;

/// Returns the writes before the finalization, and during it.
fn record(frames: &[TestFrame]) -> (Vec<Step>, Vec<Step>) {
    let mut muxer = Muxer::new_seekable(Journal::default(), header()).expect("create muxer");
    write_all(&mut muxer, frames);
    let count = muxer.get_mut().writes.len();
    let mut writes = muxer.finalize_at(END_MS * MS).expect("finalize").writes;
    let last_writes = writes.split_off(count);
    (writes, last_writes)
}

/// Repairs a file, and checks that it has the first `count` frames.
fn check_repair(input: Vec<u8>, frames: &[TestFrame], count: usize) {
    let recording = Recording::parse(Cursor::new(input)).expect("parse");
    let output = recording.remux(Vec::new()).expect("remux");
    let file = File::read(output);
    let end_ms = frames.get(count).map_or(END_MS, |frame| frame.time_ms);
    check_samples(&file, &file.indexed_samples(), &frames[..count], end_ms);
}

#[test]
fn each_step_leaves_a_readable_file() {
    let frames = small_frames(100, 30);
    let (start, steps) = record(&frames);
    // The header of the last fragment, its data, the index as a free box, its type, then the size and the type of the
    // media data.
    assert_eq!(steps.len(), 6);
    let state = |count| Journal::replay(start.iter().chain(&steps[..count]));

    // Complete boxes, that players can read from their start to their end.
    let kinds = |bytes| -> Vec<String> {
        let file = File::read(bytes);
        file.kinds().into_iter().map(str::to_owned).collect()
    };
    let recording = kinds(state(2));
    assert_eq!(recording[..3], ["ftyp", "free", "moov"]);
    assert_eq!(kinds(state(3)), [recording.as_slice(), &["free".to_owned()]].concat());
    assert_eq!(kinds(state(4)), [recording.as_slice(), &["moov".to_owned()]].concat());
    assert_eq!(kinds(state(5)), kinds(state(4)));
    assert_eq!(kinds(state(6)), ["ftyp", "mdat", "moov"]);

    let written = File::read(state(0)).fragments().concat().len();
    check_repair(state(0), &frames, written);
    for count in 2..=6 {
        check_repair(state(count), &frames, frames.len());
    }
}

#[test]
fn a_write_can_stop_anywhere() {
    let frames = small_frames(100, 30);
    let (start, steps) = record(&frames);
    let fragments = File::read(Journal::replay(start.iter().chain(&steps[..2]))).fragments();
    let written = frames.len() - fragments.last().expect("a fragment").len();
    // The last fragment starts with a key frame, and each of the others has 8 bytes.
    let keyframe_len = frames[written].sample().len();

    for (number, (offset, bytes)) in steps.iter().enumerate() {
        for len in 0..bytes.len() {
            let partial = [(*offset, bytes[..len].to_vec())];
            let file = Journal::replay(start.iter().chain(&steps[..number]).chain(&partial));
            let expected = match number {
                0 => written,
                1 => written + (len + 8).saturating_sub(keyframe_len) / 8,
                _ => frames.len(),
            };
            // The end of the last frame is not the same when others are lost.
            let recording = Recording::parse(Cursor::new(file.clone())).expect("parse");
            assert_eq!(
                recording.frame_count() as usize,
                expected,
                "{len} bytes of step {number}"
            );
            if number > 1 {
                check_repair(file, &frames, expected);
            }
        }
    }
}

/// After a power failure, the last writes are not always the ones that are missing.
#[test]
fn steps_can_be_kept_in_any_order() {
    let frames = small_frames(100, 30);
    let (start, steps) = record(&frames);
    let (last_fragment, others) = steps.split_at(2);
    let [index, index_kind, media_data_size, media_data] = others else {
        panic!("unexpected steps");
    };
    let before = || start.iter().chain(last_fragment);

    let without_index = Journal::replay(before().chain([media_data_size, media_data]));
    assert_eq!(File::read(without_index.clone()).kinds(), ["ftyp", "mdat"]);
    check_repair(without_index, &frames, frames.len());
    check_repair(
        Journal::replay(before().chain([index, media_data_size, media_data])),
        &frames,
        frames.len(),
    );
    check_repair(
        Journal::replay(before().chain([index_kind, media_data_size, media_data])),
        &frames,
        frames.len(),
    );

    // Space that was reserved, but not written.
    let mut zeros = Journal::replay(before().chain([media_data_size, media_data]));
    zeros.resize(zeros.len() + index.1.len(), 0);
    check_repair(zeros, &frames, frames.len());
}
