//! Checks that corrupted files cause neither panics, nor endless loops, nor large outputs.

use std::io::Cursor;

use xmf_mp4::{Muxer, Recording};

use crate::audio::{sound_header, write_with_sound, Packet};
use crate::events::small_recordings;
use crate::foreign::make_box;
use crate::streams::{header, mux, mux_live, small_frames, MS};

/// Small deterministic generator (SplitMix64).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        usize::try_from(self.next() % limit as u64).expect("below a usize")
    }

    fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }
}

/// One file of each kind, small enough to try many changes.
pub(crate) fn files() -> Vec<Vec<u8>> {
    let frames = small_frames(8, 4);
    let finished = mux(header(), &frames, None);
    let recording = Recording::parse(Cursor::new(&finished)).expect("parse");
    let copy = recording.remux(Vec::new()).expect("remux");
    let mut files = vec![finished, mux_live(header(), &frames, 400), copy];

    let frames = small_frames(3, 2);
    let packets: Vec<_> = (0..5).map(|number| Packet::new(10 + 20 * number)).collect();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), sound_header()).expect("create muxer");
    write_with_sound(&mut muxer, &frames, &packets);
    files.push(muxer.finalize_at(120 * MS).expect("finalize").into_inner());
    let mut muxer = Muxer::new_live(Vec::new(), sound_header()).expect("create muxer");
    write_with_sound(&mut muxer, &frames, &packets);
    files.push(muxer.finalize_at(120 * MS).expect("finalize"));

    files.extend(small_recordings());
    files
}

/// Reads and copies a file that may be invalid, and checks the size of the results.
fn check(input: &[u8]) {
    let Ok(recording) = Recording::parse(Cursor::new(input)) else {
        return;
    };
    let mut frames = recording.into_frames();
    let mut total = 0;
    // An error is only for one frame.
    for _ in 0..=input.len() {
        match frames.next_frame() {
            Ok(None) => break,
            Ok(Some(frame)) => total += frame.data.len(),
            Err(_) => {}
        }
    }
    assert!(matches!(frames.next_frame(), Ok(None)));
    // Lengths can become start codes, and the parameter sets are added to key frames.
    assert!(total <= 64 * input.len(), "{total} bytes from {}", input.len());

    let recording = Recording::parse(Cursor::new(input)).expect("parse again");
    if let Ok(output) = recording.remux(Vec::new()) {
        // Each frame can be one byte long, and have its own chunk.
        assert!(
            output.len() <= 1024 + 32 * input.len(),
            "{} bytes from {}",
            output.len(),
            input.len()
        );
    }
}

#[test]
fn any_byte_can_be_wrong() {
    for input in files() {
        let mut corrupted = input.clone();
        for (offset, original) in input.iter().copied().enumerate() {
            for value in [0x00, 0x01, 0x7F, 0x80, 0xFF, original ^ 0x01, original ^ 0x80] {
                corrupted[offset] = value;
                check(&corrupted);
            }
            corrupted[offset] = original;
        }
    }
}

#[test]
fn any_field_can_be_wrong() {
    for input in files() {
        for offset in 0..input.len() - 4 {
            for value in [0, 1, 7, 0x7FFF_FFFF, 0xFFFF_FFFF, 0x10_0000u32] {
                let mut corrupted = input.clone();
                corrupted[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
                check(&corrupted);
            }
        }
    }
}

#[test]
fn any_length_is_handled() {
    for input in files() {
        for len in 0..input.len() {
            check(&input[..len]);
        }
    }
}

#[test]
fn random_changes_are_handled() {
    let mut random = Random(1);
    for input in files() {
        for _ in 0..5000 {
            let mut corrupted = input.clone();
            for _ in 0..=random.below(8) {
                let start = random.below(corrupted.len());
                let end = (start + random.below(64)).min(corrupted.len());
                match random.below(3) {
                    0 => corrupted[start] = random.byte(),
                    1 if corrupted.len() > 128 => {
                        corrupted.drain(start..end);
                    }
                    _ => {
                        let copy = corrupted[start..end].to_vec();
                        let target = random.below(corrupted.len());
                        corrupted.splice(target..target, copy);
                    }
                }
            }
            check(&corrupted);
        }
    }
}

/// Many fragments that all claim the same data would take a time and a memory that grow with the square of the size.
#[test]
fn frames_cannot_be_larger_than_the_file_in_total() {
    let live = mux_live(header(), &small_frames(1, 1), 40);
    let start = live.windows(4).position(|kind| kind == b"moof").expect("a fragment") - 4;
    let run = [0u32, 100_000].map(u32::to_be_bytes).concat();
    // A size of 1 for each frame, whose data is the whole file.
    let track = [0x11u32, 1, 0, 0, 1].map(u32::to_be_bytes).concat();
    let fragment = make_box(
        b"moof",
        &[&make_box(
            b"traf",
            &[&make_box(b"tfhd", &[&track]), &make_box(b"trun", &[&run])],
        )],
    );
    let mut file = live[..start].to_vec();
    for _ in 0..2000 {
        file.extend_from_slice(&fragment);
    }
    let recording = Recording::parse(Cursor::new(&file)).expect("parse");
    assert!(recording.frame_count() as usize <= file.len());
    check(&file);
}

/// A table that is not in the file must not be allocated.
#[test]
fn huge_counts_are_rejected() {
    let mut file = mux(header(), &small_frames(8, 4), None);
    for kind in [b"stts", b"stsz", b"stsc", b"stco", b"stss"] {
        let start = file.windows(4).position(|window| window == kind).expect("a table");
        let count = start + if kind == b"stsz" { 12 } else { 8 };
        let original = file[count..count + 4].to_vec();
        file[count..count + 4].fill(0xFF);
        // The fragments are used instead.
        let recording = Recording::parse(Cursor::new(&file)).expect("parse");
        assert_eq!(recording.frame_count(), 8);
        file[count..count + 4].copy_from_slice(&original);
    }
}
