//! Tests of the repair tool on files that other writers could make.

use std::io::{Cursor, Read, Seek, Write};

use xmf_mp4::{ParseError, Recording};

use crate::boxes::{File, SampleEntry};
use crate::outputs::Sparse;
use crate::streams::{length_prefixed, pps, SpsSettings};

pub(crate) fn make_box(kind: &[u8; 4], payload: &[&[u8]]) -> Vec<u8> {
    let payload = payload.concat();
    let len = u32::try_from(8 + payload.len()).expect("small box");
    [&len.to_be_bytes(), kind.as_slice(), &payload].concat()
}

/// Encodes 32-bit integers.
pub(crate) fn ints(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_be_bytes()).collect()
}

fn sample_entry() -> Vec<u8> {
    let (sps, pps) = (SpsSettings::new(640, 360).encode(), pps(0, 9));
    let [_, sps_len] = u16::try_from(sps.len()).expect("small set").to_be_bytes();
    let config = make_box(
        b"avcC",
        &[&[1, 66, 0, 31, 0xFF, 0xE1, 0, sps_len], &sps, &[1, 0, 4], &pps],
    );
    let mut fixed = [0; 78];
    fixed[7] = 1;
    fixed[24..28].copy_from_slice(&[2, 128, 1, 104]);
    make_box(b"avc1", &[&fixed, &config, &make_box(b"pasp", &[&ints(&[1, 1])])])
}

/// Frames of 7, 7 and 7 bytes.
fn samples() -> Vec<u8> {
    [[0x65, 1, 0x80], [0x41, 2, 0x80], [0x65, 3, 0x80]]
        .iter()
        .flat_map(|unit| length_prefixed([unit.as_slice()]))
        .collect()
}

/// Returns a track with the given sample tables.
fn track(kind: &[u8; 4], tables: &[&[u8]]) -> Vec<u8> {
    // An old display matrix that is not the usual one, to check that it is kept.
    let mut header = ints(&[1, 0, 0, 7, 0, 0, 0, 0, 0, 0]);
    header.extend_from_slice(&ints(&[0, 1 << 16, 0, u32::MAX << 16, 0, 0, 0, 0, 1 << 30]));
    header.extend_from_slice(&ints(&[640 << 16, 360 << 16]));
    let description = make_box(b"stsd", &[&ints(&[0, 1]), &sample_entry()]);
    let table = make_box(b"stbl", &[&description, &tables.concat()]);
    make_box(
        b"trak",
        &[
            &make_box(b"tkhd", &[&header]),
            &make_box(
                b"mdia",
                &[
                    &make_box(b"mdhd", &[&ints(&[0, 0, 0, 1000, 0, 0])]),
                    &make_box(b"hdlr", &[&ints(&[0, 0]), kind, &[0; 13]]),
                    &make_box(b"minf", &[&table]),
                ],
            ),
        ],
    )
}

/// Returns a file whose sample tables are in the usual order, with other boxes around them.
fn plain_file(composition_offset: u32) -> Vec<u8> {
    let media = make_box(b"mdat", &[&samples()]);
    let start = make_box(b"ftyp", &[b"isom", &[0; 4]]);
    let movie = movie([0, 24], composition_offset);
    [start, media, make_box(b"wide", &[]), movie].concat()
}

/// Returns a `moov` for samples at a 64-bit offset.
fn movie([high, low]: [u32; 2], composition_offset: u32) -> Vec<u8> {
    let tables = [
        make_box(b"stts", &[&ints(&[0, 2, 1, 40, 2, 50])]),
        make_box(b"stss", &[&ints(&[0, 2, 1, 3])]),
        make_box(b"ctts", &[&ints(&[0, 1, 3, composition_offset])]),
        make_box(b"stsc", &[&ints(&[0, 2, 1, 2, 1, 2, 1, 1])]),
        make_box(b"stsz", &[&ints(&[0, 7, 3])]),
        make_box(b"co64", &[&ints(&[0, 2, high, low, high, low + 14])]),
    ]
    .concat();
    make_box(
        b"moov",
        &[
            &make_box(b"mvhd", &[&[0; 100]]),
            &track(b"soun", &[]),
            &track(b"vide", &[&tables]),
            &make_box(b"udta", &[b"anything"]),
        ],
    )
}

fn check_copy<R: Read + Seek>(input: R, times: &[(u64, u64, bool)]) {
    let recording = Recording::parse(input).expect("parse");
    let copy = File::read(recording.remux(Vec::new()).expect("remux"));
    let samples = copy.indexed_samples();
    let copied: Vec<(u64, u64, bool)> = samples
        .iter()
        .map(|sample| (sample.time, sample.duration, sample.is_keyframe))
        .collect();
    assert_eq!(copied, times);
    assert_eq!(copy.payload(copy.one("mdat")), self::samples());
    assert_eq!(copy.timescale_and_duration().0, 1000);
    let SampleEntry { format, boxes, .. } = copy.sample_entry();
    assert_eq!(format, "avc1");
    assert_eq!(boxes[1].0, "pasp");
    let header = copy.payload(copy.one("moov/trak/tkhd"));
    assert_eq!(header[52..56], u32::MAX.wrapping_shl(16).to_be_bytes()[..], "rotation");
}

#[test]
fn plain_files_from_other_writers_are_copied() {
    check_copy(
        Cursor::new(plain_file(0)),
        &[(0, 40, true), (40, 50, false), (90, 50, true)],
    );
}

#[test]
fn files_larger_than_4_gib_are_read() {
    let mut file = Sparse::default();
    let mut write = |bytes: &[u8]| file.write_all(bytes).expect("write");
    write(&make_box(b"ftyp", &[b"isom", &[0; 4]]));
    // The samples are at 5 GiB, in an `mdat` whose size is on 64 bits.
    let size = (5u64 << 30) + 21 - 16;
    write(&[&[0, 0, 0, 1], b"mdat".as_slice(), &size.to_be_bytes()].concat());
    file.skip((5 << 30) - 32);
    file.write_all(&samples()).expect("write");
    file.write_all(&movie([1, 1 << 30], 0)).expect("write");
    check_copy(file, &[(0, 40, true), (40, 50, false), (90, 50, true)]);
}

#[test]
fn reordered_frames_are_rejected() {
    let error = Recording::parse(Cursor::new(plain_file(10))).expect_err("unsupported");
    assert!(
        matches!(error, ParseError::Invalid { reason, .. } if reason == "reordered frames are not supported"),
        "{error:?}"
    );
}

#[test]
fn fragments_from_other_writers_are_copied() {
    let tables = [
        make_box(b"stts", &[&ints(&[0, 0])]),
        make_box(b"stsc", &[&ints(&[0, 0])]),
        make_box(b"stsz", &[&ints(&[0, 0, 0])]),
        make_box(b"stco", &[&ints(&[0, 0])]),
    ]
    .concat();
    // The defaults are a duration of 40, a size of 7, and key frames.
    let defaults = make_box(b"mvex", &[&make_box(b"trex", &[&ints(&[0, 7, 1, 40, 7, 0])])]);
    let start = make_box(b"moov", &[&track(b"vide", &[&tables]), &defaults]);
    let media = make_box(b"mdat", &[&samples()]);
    let media_offset = u32::try_from(start.len() + 8).expect("small file");

    let other_track = make_box(b"traf", &[&make_box(b"tfhd", &[&ints(&[0, 8])])]);
    // Everything comes from the defaults. The position is absolute, and the time is on 32 bits.
    let first = make_box(
        b"moof",
        &[
            &other_track,
            &make_box(
                b"traf",
                &[
                    &make_box(b"tfhd", &[&ints(&[1, 7, 0, media_offset])]),
                    &make_box(b"tfdt", &[&ints(&[0, 5000])]),
                    &make_box(b"trun", &[&ints(&[0, 1])]),
                ],
            ),
        ],
    );
    // Two runs: the second one follows the first one. Everything comes from the samples. There is a gap of 10 before.
    let second = make_box(
        b"moof",
        &[&make_box(
            b"traf",
            &[
                &make_box(b"tfhd", &[&ints(&[1, 7, 0, media_offset + 7])]),
                &make_box(b"tfdt", &[&ints(&[0, 5050])]),
                &make_box(b"trun", &[&ints(&[0xF00, 1, 30, 7, 0x1_0000, 0])]),
                &make_box(b"trun", &[&ints(&[0x700, 1, 20, 7, 0])]),
            ],
        )],
    );
    let file = [start, media, first, second].concat();
    check_copy(Cursor::new(file), &[(0, 50, true), (50, 30, false), (80, 20, true)]);
}
