//! Reads streams, and computes the MD5 of frames.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use xmf_vp9::{Decoder, DecoderConfig, Frame};

/// The streams of `tests/data`.
pub(crate) const FIXTURES: [&str; 10] = [
    "cadeau",
    "cadeau-tiles",
    "adaptive",
    "altref",
    "intra-only",
    "scaled",
    "i440",
    "i444",
    "i420-12bit",
    "i422-10bit",
];

pub(crate) fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
        .with_extension("ivf")
}

/// The packets of a stream of `tests/data`.
pub(crate) fn fixture(name: &str) -> Vec<Vec<u8>> {
    read_packets(&fixture_path(name))
}

pub(crate) fn decoder(threads: usize) -> Decoder {
    Decoder::new(DecoderConfig {
        threads,
        ..DecoderConfig::default()
    })
}

/// The packets of an IVF or WebM file.
pub(crate) fn read_packets(path: &Path) -> Vec<Vec<u8>> {
    let data = fs::read(path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    if data.starts_with(b"DKIF") {
        ivf_packets(&data)
    } else {
        let mut packets = Vec::new();
        webm_packets(&data, &mut packets);
        packets
    }
}

fn ivf_packets(data: &[u8]) -> Vec<Vec<u8>> {
    let header_len = usize::from(u16::from_le_bytes([data[6], data[7]]));
    let mut packets = Vec::new();
    let mut rest = &data[header_len..];
    // Each packet has a size of 4 bytes and a timestamp of 8 bytes.
    while rest.len() >= 12 {
        let size = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
        let size = usize::try_from(size).expect("sizes fit in usize");
        let (packet, next) = rest[12..].split_at(size.min(rest.len() - 12));
        packets.push(packet.to_vec());
        rest = next;
    }
    packets
}

/// Adds the content of the blocks of a WebM file with a single track.
fn webm_packets(mut data: &[u8], packets: &mut Vec<Vec<u8>>) {
    const SEGMENT: u64 = 0x1853_8067;
    const CLUSTER: u64 = 0x1f43_b675;
    const BLOCK_GROUP: u64 = 0xa0;
    const BLOCK: u64 = 0xa1;
    const SIMPLE_BLOCK: u64 = 0xa3;

    while !data.is_empty() {
        let id_len = vint_len(data);
        let id = big_endian(&data[..id_len]);
        data = &data[id_len..];
        let size_len = vint_len(data);
        // The size does not include the bit that marks its own length. All ones: until the end of the data.
        let mask = (1 << (7 * size_len)) - 1;
        let size = big_endian(&data[..size_len]) & mask;
        data = &data[size_len..];
        let size = if size == mask {
            data.len()
        } else {
            usize::try_from(size).expect("sizes fit in usize").min(data.len())
        };
        let (content, next) = data.split_at(size);
        match id {
            SEGMENT | CLUSTER | BLOCK_GROUP => webm_packets(content, packets),
            // Track number, timestamp and flags take 4 bytes.
            BLOCK | SIMPLE_BLOCK => packets.push(content[4..].to_vec()),
            _ => {}
        }
        data = next;
    }
}

fn vint_len(data: &[u8]) -> usize {
    let len = data[0].leading_zeros() + 1;
    usize::try_from(len).expect("at most 9")
}

fn big_endian(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |value, &byte| (value << 8) | u64::from(byte))
}

/// MD5 of the planes of a frame, as in the `.md5` files of the libvpx test vectors.
pub(crate) fn frame_md5(frame: &Frame) -> String {
    md5_of(frame.planes().iter().flat_map(|plane| plane.rows()))
}

#[allow(single_use_lifetimes)] // Needed by Rust 1.74.
pub(crate) fn md5_of<'a>(rows: impl Iterator<Item = &'a [u8]>) -> String {
    let mut md5 = Md5::new();
    for row in rows {
        md5.update(row);
    }
    md5.finalize().iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("writing to a string does not fail");
        text
    })
}

/// A xorshift generator, to always damage the streams in the same way.
pub(crate) struct Random(pub u64);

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

/// Damages one packet of a stream.
pub(crate) fn damage(packets: &mut Vec<Vec<u8>>, random: &mut Random) {
    let index = random.below(packets.len());
    let other = random.below(packets.len());
    let packet = &mut packets[index];
    let len = packet.len();
    match random.below(6) {
        // Bit flips anywhere.
        0 => {
            for _ in 0..=random.below(8) {
                packet[random.below(len)] ^= 1 << random.below(8);
            }
        }
        // Bit flips in the frame header.
        1 => {
            for _ in 0..=random.below(3) {
                packet[random.below(len.min(16))] ^= 1 << random.below(8);
            }
        }
        2 => packet.truncate(random.below(len + 1)),
        // Random bytes at the end, where the superframe index is.
        3 => {
            for _ in 0..=random.below(3) {
                packet[len - 1 - random.below(len.min(12))] = random.byte();
            }
        }
        4 => {
            for _ in 0..=random.below(6) {
                packet.push(random.byte());
            }
        }
        _ => {
            packets.swap(index, other);
            packets.remove(0);
        }
    }
}
