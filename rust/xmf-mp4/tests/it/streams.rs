//! H.264 streams to write: a real one, and small ones made on the fly.

use std::io::Cursor;

use xmf_mp4::{Codec, Colour, Frame, MovieHeader, Muxer, VideoTrack};

use crate::boxes::{File, ReadSample};
use crate::outputs::{Bytes, Pipe};

/// Stream from the tests of openh264, made by Cisco: 10 frames of 152x100 pixels, whose first one is a key frame.
const STATIC: &[u8] = include_bytes!("../data/Static.264");

pub(crate) const MS: u64 = 1_000_000;

/// Units of the time scale in a millisecond.
pub(crate) const UNITS: u64 = 90;

/// Frame with what the file must contain for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TestFrame {
    pub(crate) time_ms: u64,
    pub(crate) is_keyframe: bool,
    /// NAL units, without start codes.
    pub(crate) units: Vec<Vec<u8>>,
}

impl TestFrame {
    pub(crate) fn new(time_ms: u64, is_keyframe: bool, units: &[&[u8]]) -> Self {
        Self {
            time_ms,
            is_keyframe,
            units: units.iter().map(|unit| unit.to_vec()).collect(),
        }
    }

    /// As the encoder gives it.
    pub(crate) fn encode(&self) -> Vec<u8> {
        self.units
            .iter()
            .flat_map(|unit| [&[0, 0, 0, 1], unit.as_slice()].concat())
            .collect()
    }

    /// As it is in a file, when its parameter sets are in the sample entry.
    pub(crate) fn sample(&self) -> Vec<u8> {
        let units = self.units.iter().filter(|unit| !matches!(unit[0] & 31, 7 | 8));
        length_prefixed(units.map(Vec::as_slice))
    }
}

#[allow(single_use_lifetimes)] // It cannot be elided here in Rust 1.74.
pub(crate) fn length_prefixed<'data>(units: impl IntoIterator<Item = &'data [u8]>) -> Vec<u8> {
    units
        .into_iter()
        .flat_map(|unit| {
            let len = u32::try_from(unit.len()).expect("small unit");
            [&len.to_be_bytes(), unit].concat()
        })
        .collect()
}

/// Real frames, repeated so that there are several key frames. Their timestamps are irregular.
pub(crate) fn real_frames(repetitions: usize) -> Vec<TestFrame> {
    let mut starts: Vec<usize> = (0..STATIC.len() - 3)
        .filter(|start| STATIC[*start..].starts_with(&[0, 0, 0, 1]))
        .collect();
    starts.push(STATIC.len());
    let units: Vec<&[u8]> = starts.windows(2).map(|pair| &STATIC[pair[0] + 4..pair[1]]).collect();
    // Each frame is a single slice, and the parameter sets come first.
    let (first, others) = (&units[..3], &units[3..]);
    assert_eq!(first.iter().map(|unit| unit[0] & 31).collect::<Vec<_>>(), [7, 8, 5]);
    assert_eq!(others.len(), 9);

    let mut time_ms = 0;
    let mut frames = Vec::new();
    for _ in 0..repetitions {
        for position in 0..=others.len() {
            frames.push(match position.checked_sub(1) {
                None => TestFrame::new(time_ms, true, first),
                Some(position) => TestFrame::new(time_ms, false, &others[position..=position]),
            });
            time_ms += [33, 34, 33, 250, 7, 100][frames.len() % 6];
        }
    }
    frames
}

/// Writes bits, most significant first. The result must not need bytes that prevent start codes.
#[derive(Debug, Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bit_count: usize,
}

impl BitWriter {
    fn put(&mut self, value: u32, count: u32) -> &mut Self {
        for position in (0..count).rev() {
            if self.bit_count % 8 == 0 {
                self.bytes.push(0);
            }
            if value >> position & 1 == 1 {
                *self.bytes.last_mut().expect("a byte") |= 0x80 >> (self.bit_count % 8);
            }
            self.bit_count += 1;
        }
        self
    }

    fn golomb(&mut self, value: u32) -> &mut Self {
        let code = value + 1;
        let len = code.ilog2();
        self.put(0, len).put(code, len + 1)
    }
}

/// What varies in the sequence parameter sets of the tests.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SpsSettings {
    pub(crate) profile: u8,
    pub(crate) id: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Only for high profiles. 1 is 4:2:0, 2 is 4:2:2, 3 is 4:4:4.
    pub(crate) chroma_format: u32,
    pub(crate) depth: u32,
    pub(crate) is_interlaced: bool,
    pub(crate) has_scaling_lists: bool,
}

impl SpsSettings {
    pub(crate) const fn new(width: u32, height: u32) -> Self {
        Self {
            profile: 66,
            id: 0,
            width,
            height,
            chroma_format: 1,
            depth: 8,
            is_interlaced: false,
            has_scaling_lists: false,
        }
    }

    pub(crate) fn encode(self) -> Vec<u8> {
        let mut bits = BitWriter::default();
        bits.put(0x67, 8).put(self.profile.into(), 8).put(0, 8).put(31, 8);
        bits.golomb(self.id);
        if self.profile == 100 || self.profile == 122 || self.profile == 244 {
            bits.golomb(self.chroma_format);
            if self.chroma_format == 3 {
                bits.put(0, 1);
            }
            bits.golomb(self.depth - 8).golomb(self.depth - 8).put(0, 1);
            bits.put(self.has_scaling_lists.into(), 1);
            if self.has_scaling_lists {
                // The first list changes at each value, the second one ends at once, and the others are absent.
                bits.put(1, 1);
                (0..16).for_each(|_| {
                    bits.golomb(1);
                });
                bits.put(1, 1).golomb(16);
                bits.put(0, if self.chroma_format == 3 { 10 } else { 6 });
            }
        }
        let fields = if self.is_interlaced { 2 } else { 1 };
        let (units, rows) = (self.width.div_ceil(16), self.height.div_ceil(16 * fields));
        bits.golomb(0).golomb(2).golomb(1).put(0, 1);
        bits.golomb(units - 1).golomb(rows - 1);
        if self.is_interlaced {
            bits.put(0, 1).put(1, 1);
        } else {
            bits.put(1, 1);
        }
        bits.put(1, 1);
        let unit_x = if self.chroma_format == 3 { 1 } else { 2 };
        let unit_y = if self.chroma_format == 1 { 2 * fields } else { fields };
        bits.put(1, 1).golomb(0).golomb((units * 16 - self.width) / unit_x);
        bits.golomb(0).golomb((rows * 16 * fields - self.height) / unit_y);
        bits.put(0, 1).put(1, 1);
        assert!(!bits.bytes.windows(3).any(|bytes| bytes[..2] == [0, 0] && bytes[2] <= 3));
        bits.bytes
    }
}

/// Returns a picture parameter set with an ID from 0 to 6, and a value that does not matter here.
pub(crate) fn pps(id: u8, value: u8) -> Vec<u8> {
    let id_bits = [0x80, 0x40, 0x60, 0x20, 0x28, 0x30, 0x38][usize::from(id)];
    vec![0x68, id_bits | 1, value, 0x80]
}

/// Returns a small frame. Key frames have the parameter sets of a video of the given size.
pub(crate) fn small_frame(time_ms: u64, size: Option<(u32, u32)>) -> TestFrame {
    let [.., low] = time_ms.to_be_bytes();
    match size {
        Some((width, height)) => TestFrame::new(
            time_ms,
            true,
            &[
                &SpsSettings::new(width, height).encode(),
                &pps(0, 9),
                &[0x65, 1, low, 0x80],
            ],
        ),
        None => TestFrame::new(time_ms, false, &[&[0x41, 2, low, 0x80]]),
    }
}

/// Returns a key frame every `interval` frames, 40 ms apart.
pub(crate) fn small_frames(count: usize, interval: usize) -> Vec<TestFrame> {
    (0..count)
        .map(|position| small_frame(position as u64 * 40, (position % interval == 0).then_some((640, 360))))
        .collect()
}

pub(crate) fn header() -> MovieHeader {
    let mut video = VideoTrack::new(Codec::H264);
    video.colour = Some(Colour::full_range_bt709());
    MovieHeader::new(video)
}

pub(crate) fn write_all<W: std::io::Write>(muxer: &mut Muxer<W>, frames: &[TestFrame]) {
    for frame in frames {
        muxer
            .write_frame(Frame::video(frame.time_ms * MS, frame.is_keyframe, &frame.encode()))
            .expect("write frame");
    }
}

/// Writes a finished file.
pub(crate) fn mux(header: MovieHeader, frames: &[TestFrame], end_ms: Option<u64>) -> Vec<u8> {
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
    write_all(&mut muxer, frames);
    let output = match end_ms {
        Some(end_ms) => muxer.finalize_at(end_ms * MS),
        None => muxer.finalize(),
    };
    output.expect("finalize").into_inner()
}

pub(crate) fn mux_live(header: MovieHeader, frames: &[TestFrame], end_ms: u64) -> Vec<u8> {
    let mut muxer = Muxer::new_live(Pipe::default(), header).expect("create muxer");
    write_all(&mut muxer, frames);
    muxer.finalize_at(end_ms * MS).expect("finalize").bytes
}

/// Checks that samples are the given frames. The last one lasts until `end_ms`.
pub(crate) fn check_samples<B: Bytes>(file: &File<B>, samples: &[ReadSample], frames: &[TestFrame], end_ms: u64) {
    assert_eq!(samples.len(), frames.len());
    let ends = frames.iter().skip(1).map(|frame| frame.time_ms).chain([end_ms]);
    for (number, ((sample, frame), end)) in samples.iter().zip(frames).zip(ends).enumerate() {
        let times = (sample.time, sample.duration);
        assert_eq!(
            times,
            (frame.time_ms * UNITS, (end - frame.time_ms) * UNITS),
            "sample {number}"
        );
        assert_eq!(sample.is_keyframe, frame.is_keyframe, "sample {number}");
        assert!(file.data(sample) == frame.sample(), "sample {number}");
    }
}
