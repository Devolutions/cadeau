//! Reads streams, computes the MD5 of frames, and damages packets.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use xmf_vp8::Frame;

/// The streams of `tests/data`.
pub(crate) const FIXTURES: [&str; 4] = ["cadeau", "altref", "partitions", "profile3"];

/// The packets of `tests/data/{name}.ivf`.
pub(crate) fn fixture(name: &str) -> Vec<Vec<u8>> {
    read_ivf(&data_path(name).with_extension("ivf"))
}

/// The lines of `tests/data/{name}.md5`.
pub(crate) fn expected_md5s(name: &str) -> Vec<String> {
    let path = data_path(name).with_extension("md5");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    text.lines().map(str::to_owned).collect()
}

fn data_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn read_ivf(path: &Path) -> Vec<Vec<u8>> {
    let data = fs::read(path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let mut packets = Vec::new();
    let mut rest = &data[32..];
    // Each packet has a size of 4 bytes and a timestamp of 8 bytes.
    while let Some((header, data)) = rest.get(..12).zip(rest.get(12..)) {
        let size = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let (packet, next) = data.split_at(usize::try_from(size).expect("sizes fit in usize"));
        packets.push(packet.to_vec());
        rest = next;
    }
    packets
}

/// MD5 of the planes of a frame.
pub(crate) fn frame_md5(frame: &Frame) -> String {
    let mut md5 = Md5::new();
    for plane in frame.planes() {
        for row in plane.rows() {
            md5.update(row);
        }
    }
    hex(md5)
}

pub(crate) fn hex(md5: Md5) -> String {
    md5.finalize().iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("writing to a string does not fail");
        text
    })
}

/// A xorshift generator, to always make the same streams and the same damage.
pub(crate) struct Random(u64);

impl Random {
    pub(crate) fn new(seed: u64) -> Self {
        // Close seeds must not give similar numbers.
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// A number below `end`.
    pub(crate) fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let end = u64::try_from(end).expect("usize fits in u64");
        usize::try_from((self.0 >> 8) % end).expect("below a usize")
    }

    pub(crate) fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).expect("below 256")
    }

    /// True one time in `count`.
    pub(crate) fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }
}

/// Damages about one packet in three.
pub(crate) fn damage(packets: &mut Vec<Vec<u8>>, random: &mut Random) {
    for index in (0..packets.len()).rev() {
        let len = packets[index].len();
        let packet = &mut packets[index];
        match random.below(18) {
            // Bit flips anywhere, except in the size of key frames: they rarely give a different result.
            0 => {
                for _ in 0..=random.below(8) {
                    let position = 10 + random.below(len);
                    if let Some(byte) = packet.get_mut(position) {
                        *byte ^= 1 << random.below(8);
                    }
                }
            }
            // Bit flips in the frame header.
            1 => {
                for _ in 0..=random.below(3) {
                    packet[random.below(len.min(40))] ^= 1 << random.below(8);
                }
            }
            2 => packet.truncate(1 + random.below(len)),
            3 => packet.truncate(1 + random.below(len.min(16))),
            4 => {
                let start = random.below(len);
                packet[start..].iter_mut().for_each(|byte| *byte = random.byte());
            }
            5 => {
                packets.remove(index);
            }
            6 => {
                let other = random.below(packets.len());
                packets.swap(index, other);
            }
            _ => {}
        }
    }
}

/// Key frames without a first partition that end inside of their header of 10 bytes, or right after it. Some have a wrong
/// start code.
pub(crate) fn short_key_frames() -> impl Iterator<Item = Vec<u8>> {
    (1..=10).flat_map(|len| {
        let [valid, invalid] =
            [0x9d, 0x9c].map(|start_code| [0x10, 0, 0, start_code, 0x01, 0x2a, 16, 0, 16, 0][..len].to_vec());
        [valid, invalid]
    })
}
