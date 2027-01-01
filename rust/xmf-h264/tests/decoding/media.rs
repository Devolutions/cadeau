//! Reads streams, and computes the MD5 of frames.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use xmf_h264::{access_units, DecodeError, Decoder, Frame};

/// A stream, with the number of its frames and the MD5 of all their samples.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stream {
    pub(crate) name: &'static str,
    pub(crate) frames: usize,
    pub(crate) md5: &'static str,
}

const fn stream(name: &'static str, frames: usize, md5: &'static str) -> Stream {
    Stream { name, frames, md5 }
}

/// The streams of `tests/data`.
pub(crate) const FIXTURES: [Stream; 4] = [
    stream("test_vd_1d.264", 9, "ee19ae532729a814e84ff7b52e8a9a87"),
    stream("test_vd_rc.264", 9, "bb78ac508ab004fe6c66c85a33b6128f"),
    stream(
        "Cisco_Men_whisper_640x320_CABAC_Bframe_9.264",
        9,
        "4b066601ae83b70157f244e9091da3a0",
    ),
    stream(
        "Cisco_Men_whisper_640x320_CAVLC_Bframe_9.264",
        9,
        "dbd87880bdd470abf00953b5e9955b6c",
    ),
];

/// Streams in many formats, with the number of bits and the chroma format that change in the middle.
///
/// openh264 cannot decode them. The MD5s are those of FFmpeg 9.1.
#[cfg(feature = "chroma-formats")]
pub(crate) const FORMATS: Stream = stream("formats.264", 68, "70a54dedef2290b1e35a4d9aeccaed16");
#[cfg(feature = "deep-color")]
pub(crate) const DEEP_FORMATS: Stream = stream("deep_formats.264", 88, "d854c2771011dc79b076eab4815758eb");

/// Streams whose frames are not those of openh264, on purpose.
///
/// They use temporal direct prediction. openh264 differs from the specification there in two cases, see `PORTING.md`.
/// These MD5s are those of this decoder and of FFmpeg 9.1.
pub(crate) const TEMPORAL_DIRECT: [Stream; 6] = [
    stream(
        "VID_1280x544_cabac_temporal_direct.264",
        151,
        "0257b56f3fa9d10c6eed4bbbb256c95a",
    ),
    stream(
        "VID_1280x544_cavlc_temporal_direct.264",
        151,
        "1fae413726b8ea67da3d986bb5a68f2e",
    ),
    stream(
        "VID_1280x720_cabac_temporal_direct.264",
        300,
        "baf507065b3ee34f8b18b6a13e8c68f6",
    ),
    stream(
        "VID_1280x720_cavlc_temporal_direct.264",
        300,
        "46e7cbcfa0ac27f809f3e40dd830a7ab",
    ),
    stream(
        "VID_1920x1080_cabac_temporal_direct.264",
        54,
        "e59c9318e3f733d016ebfcdec98a95fb",
    ),
    stream(
        "VID_1920x1080_cavlc_temporal_direct.264",
        54,
        "ad1f938ad9d5d30d6059dbf44a04cb3d",
    ),
];

/// A stream that only has a layer above the base one, which this decoder ignores.
pub(crate) const WITHOUT_BASE_LAYER: &str = "sps_subsetsps_bothVUI.264";

pub(crate) fn fixture(stream: Stream) -> Vec<u8> {
    read(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(stream.name),
    )
}

pub(crate) fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// The folder of the streams of openh264, if there is one.
pub(crate) fn streams_folder() -> Option<PathBuf> {
    env::var_os("OPENH264_STREAMS").map(PathBuf::from)
}

/// What a whole stream gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decoded {
    pub(crate) frames: usize,
    pub(crate) md5: String,
    pub(crate) result: Result<(), DecodeError>,
}

impl Decoded {
    /// What a stream without errors must give.
    pub(crate) fn expected(stream: Stream) -> Self {
        Self {
            frames: stream.frames,
            md5: stream.md5.to_owned(),
            result: Ok(()),
        }
    }
}

/// Decodes a stream with start codes. Continues after errors, but only returns the first one.
pub(crate) fn decode(data: &[u8]) -> Decoded {
    decode_packets(&mut Decoder::default(), access_units(data))
}

pub(crate) fn decode_packets(decoder: &mut Decoder, packets: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Decoded {
    let mut md5 = FramesMd5::default();
    let mut result = Ok(());
    for packet in packets {
        result = result.and(decoder.decode(packet.as_ref()));
        while let Some(frame) = decoder.next_frame() {
            md5.add_frame(&frame);
        }
    }
    decoder.flush();
    while let Some(frame) = decoder.next_frame() {
        md5.add_frame(&frame);
    }
    md5.finish(result)
}

/// Computes the MD5 of all the frames of a stream, without the padding.
#[derive(Default)]
pub(crate) struct FramesMd5 {
    md5: Md5,
    frames: usize,
}

impl FramesMd5 {
    /// Samples of more than 8 bits are two bytes, with the lowest one first.
    fn add_frame(&mut self, frame: &Frame) {
        if let Some(planes) = frame.deep_planes() {
            self.frames += 1;
            for sample in planes.iter().flat_map(|plane| plane.rows()).flatten() {
                self.md5.update(sample.to_le_bytes());
            }
            return;
        }
        self.add_rows(frame.planes().iter().flat_map(|plane| plane.rows()));
    }

    /// Adds the rows of all the planes of a frame.
    #[allow(single_use_lifetimes)] // Needed by Rust 1.74.
    pub(crate) fn add_rows<'a>(&mut self, rows: impl Iterator<Item = &'a [u8]>) {
        self.frames += 1;
        rows.for_each(|row| self.md5.update(row));
    }

    pub(crate) fn finish(self, result: Result<(), DecodeError>) -> Decoded {
        let md5 = self.md5.finalize().iter().fold(String::new(), |mut text, byte| {
            write!(text, "{byte:02x}").expect("writing to a string does not fail");
            text
        });
        Decoded {
            frames: self.frames,
            md5,
            result,
        }
    }
}

/// A xorshift generator, to always damage the streams in the same way.
pub(crate) struct Random(pub(crate) u64);

impl Random {
    /// A number below `end`.
    pub(crate) fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let end = u64::try_from(end).expect("usize fits in u64");
        usize::try_from(self.0 % end).expect("below a usize")
    }

    pub(crate) fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).expect("below 256")
    }
}
