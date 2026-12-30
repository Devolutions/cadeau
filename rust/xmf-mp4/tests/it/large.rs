//! Tests of the 64-bit cases, without large files.

use xmf_mp4::{Frame, Muxer, Recording};

use crate::boxes::{File, ReadSample};
use crate::outputs::{Bytes, Sparse};
use crate::streams::{header, mux, small_frame, MS};

const FRAME_COUNT: u64 = 70;
const FRAME_LEN: usize = 64 * 1024 * 1024;
/// Size of the parameter sets, which are in front of the first frame.
const SETS_LEN: u64 = 22;

fn check(file: &File<Sparse>, samples: &[ReadSample], count: usize) {
    assert_eq!(samples.len(), count);
    for (number, sample) in (0u64..).zip(samples) {
        assert_eq!((sample.time, sample.is_keyframe), (number * 90_000, number == 0));
        let sets_len = if number == 0 { SETS_LEN } else { 0 };
        let start = file.bytes.read(sample.offset + sets_len, 8);
        let len = u32::try_from(sample.len - sets_len - 4).expect("32 bits");
        let kind = if number == 0 { 0x65 } else { 0x41 };
        let [.., low] = number.to_be_bytes();
        assert_eq!(start, [&len.to_be_bytes()[..], &[kind, 2, low, 0x80]].concat());
        assert_eq!(file.bytes.read(sample.offset + sample.len - 2, 2), [Sparse::FILLER; 2]);
    }
}

/// The unit tests of `remux.rs` check the same limits without any data.
#[test]
#[cfg_attr(debug_assertions, ignore = "takes a minute without optimizations")]
fn files_can_be_larger_than_4_gib() {
    let mut muxer = Muxer::new_seekable(Sparse::default(), header()).expect("create muxer");
    let sets = small_frame(0, Some((640, 360))).encode();
    let sets = &sets[..sets.len() - 8];
    assert_eq!(sets.len() as u64, SETS_LEN);
    for number in 0..FRAME_COUNT {
        let is_keyframe = number == 0;
        let [.., low] = number.to_be_bytes();
        let mut data = if is_keyframe { sets.to_vec() } else { Vec::new() };
        data.extend_from_slice(&[0, 0, 0, 1, if is_keyframe { 0x65 } else { 0x41 }, 2, low, 0x80]);
        data.resize(FRAME_LEN, Sparse::FILLER);
        muxer
            .write_frame(Frame::video(number * 1000 * MS, is_keyframe, &data))
            .expect("write frame");
    }
    let output = muxer.finalize_at(FRAME_COUNT * 1000 * MS).expect("finalize");
    assert!(output.stored_len() < 1024 * 1024);

    let file = File::read(output.clone());
    assert_eq!(file.kinds(), ["ftyp", "mdat", "moov"]);
    assert!(file.one("mdat").payload.end > u64::from(u32::MAX));
    assert_eq!(file.all("moov/trak/mdia/minf/stbl/co64").len(), 1);
    check(&file, &file.indexed_samples(), 70);

    // Without its index, and with an incomplete last frame.
    let mut truncated = output.clone();
    truncated.truncate(file.one("mdat").payload.end - 1);
    for (input, count) in [(output, 70), (truncated, 69)] {
        let recording = Recording::parse(input).expect("parse");
        let copy = File::read(recording.remux(Sparse::default()).expect("remux"));
        assert_eq!(copy.kinds(), ["ftyp", "moov", "mdat"]);
        assert_eq!(copy.all("moov/trak/mdia/minf/stbl/co64").len(), 1);
        let data = copy.one("mdat");
        assert_eq!(data.payload.start - data.offset, 16);
        check(&copy, &copy.indexed_samples(), count);
    }
}

#[test]
fn recordings_can_be_longer_than_32_bits() {
    let hour_ms = 3_600_000;
    let mut frames = vec![small_frame(0, Some((640, 360)))];
    // 2^32 units are 13 hours and 15 minutes.
    frames.extend((1..=4).map(|number| small_frame(number * 5 * hour_ms, None)));
    let bytes = mux(header(), &frames, Some(21 * hour_ms));
    let expected: Vec<u64> = (0..=4).map(|number| number * 5 * 3600 * 90_000).collect();

    let unfinished =
        bytes[..usize::try_from(File::read(bytes.clone()).one("mdat").payload.end).expect("small")].to_vec();
    let mut files = vec![bytes.clone()];
    for input in [bytes, unfinished] {
        let recording = Recording::parse(std::io::Cursor::new(input)).expect("parse");
        assert_eq!(recording.duration_ns(), 21 * hour_ms * MS);
        files.push(recording.remux(Vec::new()).expect("remux"));
    }
    for file in files {
        let file = File::read(file);
        assert_eq!(file.timescale_and_duration(), (90_000, 21 * 3600 * 90_000));
        for path in ["moov/mvhd", "moov/trak/tkhd", "moov/trak/mdia/mdhd"] {
            assert_eq!(file.payload(file.one(path))[0], 1, "version of {path}");
        }
        let times: Vec<u64> = file.indexed_samples().iter().map(|sample| sample.time).collect();
        assert_eq!(times, expected);
    }
}
