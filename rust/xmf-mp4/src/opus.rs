//! Opus: its packets, which are the samples of the file, and its header, which is a box here.
//!
//! This follows RFC 6716 for the packets, RFC 7845 for the header, and "Encapsulation of Opus in ISO Base Media File
//! Format" for the box.

use crate::boxes::{kind, put_box};

/// Units per second of the times of Opus, whatever the sampling frequency of the sound was.
pub(crate) const TIMESCALE: u32 = 48_000;

/// Sound to decode before it is right after a seek, in samples: 80 ms.
pub(crate) const PRE_ROLL: u32 = 3_840;

/// Longest packet, in samples: 120 ms.
const MAX_PACKET_LEN: u32 = 5_760;

const MAGIC: &[u8; 8] = b"OpusHead";

/// Length of the header, and of the payload of the box, up to the channel mapping.
const HEADER_LEN: usize = 19;
const BOX_LEN: usize = 11;

/// Returns the duration of a packet, or `None` if it is not valid.
pub(crate) fn packet_len(packet: &[u8]) -> Option<u32> {
    let first = *packet.first()?;
    let mode = first >> 3;
    let size = usize::from(mode & 3);
    let frame_len = match mode {
        0..=11 => [480, 960, 1_920, 2_880][size],
        12..=15 => [480, 960][size & 1],
        _ => [120, 240, 480, 960][size],
    };
    let count = match first & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(packet.get(1)? & 0x3F),
    };
    let len = frame_len * count;
    (1..=MAX_PACKET_LEN).contains(&len).then_some(len)
}

/// Returns a packet of 20 ms of silence, or `None` if the stream has more than two channels.
pub(crate) fn silence(head: &Head<'_>) -> Option<Vec<u8>> {
    /// CELT, for the whole bandwidth, 20 ms.
    const MODE: u8 = 31 << 3;
    /// A frame that only has the flag of silence.
    const FRAME: [u8; 2] = [0xFF, 0xFE];

    let is_stereo = head.channels == 2;
    (head.mapping_family == 0).then(|| vec![MODE | u8::from(is_stereo) << 2, FRAME[0], FRAME[1]])
}

/// Header of a stream, `OpusHead`, with only what the file needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Head<'data> {
    pub(crate) channels: u8,
    /// Samples to drop at the start.
    pub(crate) pre_skip: u16,
    input_rate: u32,
    gain: u16,
    mapping_family: u8,
    /// Empty for the family 0.
    mapping: &'data [u8],
}

impl<'data> Head<'data> {
    pub(crate) fn parse(data: &'data [u8]) -> Option<Self> {
        let (header, mapping) = (data.get(..HEADER_LEN)?, &data[HEADER_LEN..]);
        // Versions up to 15 can be read as the first one.
        let &[version, channels, p0, p1, r0, r1, r2, r3, g0, g1, mapping_family] = header.strip_prefix(MAGIC)? else {
            return None;
        };
        let head = Self {
            channels,
            pre_skip: u16::from_le_bytes([p0, p1]),
            input_rate: u32::from_le_bytes([r0, r1, r2, r3]),
            gain: u16::from_le_bytes([g0, g1]),
            mapping_family,
            mapping: mapping_of(channels, mapping_family, mapping)?,
        };
        (version <= 15).then_some(head)
    }

    /// Reads the payload of a `dOps` box.
    pub(crate) fn from_box(payload: &'data [u8]) -> Option<Self> {
        let (header, mapping) = (payload.get(..BOX_LEN)?, &payload[BOX_LEN..]);
        let &[0, channels, p1, p0, r3, r2, r1, r0, g1, g0, mapping_family] = header else {
            return None;
        };
        Some(Self {
            channels,
            pre_skip: u16::from_be_bytes([p1, p0]),
            input_rate: u32::from_be_bytes([r3, r2, r1, r0]),
            gain: u16::from_be_bytes([g1, g0]),
            mapping_family,
            mapping: mapping_of(channels, mapping_family, mapping)?,
        })
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&[1, self.channels]);
        bytes.extend_from_slice(&self.pre_skip.to_le_bytes());
        bytes.extend_from_slice(&self.input_rate.to_le_bytes());
        bytes.extend_from_slice(&self.gain.to_le_bytes());
        bytes.push(self.mapping_family);
        bytes.extend_from_slice(self.mapping);
        bytes
    }

    pub(crate) fn put_box(&self, out: &mut Vec<u8>) {
        put_box(out, kind::DOPS, |out| {
            out.extend_from_slice(&[0, self.channels]);
            out.extend_from_slice(&self.pre_skip.to_be_bytes());
            out.extend_from_slice(&self.input_rate.to_be_bytes());
            out.extend_from_slice(&self.gain.to_be_bytes());
            out.push(self.mapping_family);
            out.extend_from_slice(self.mapping);
        });
    }
}

/// Returns the bytes that tell where the channels are, or `None` if they are missing or if there are too many channels.
fn mapping_of(channels: u8, family: u8, rest: &[u8]) -> Option<&[u8]> {
    match (family, channels) {
        (_, 0) => None,
        (0, 1 | 2) => Some(&[]),
        (0, _) => None,
        // The number of streams, how many of them have two channels, and the position of each channel.
        _ => rest.get(..2 + usize::from(channels)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boxes::BOX_HEADER_LEN;

    #[test]
    fn packets_have_the_duration_of_their_frames() {
        for (packet, expected) in [
            (&[0x00, 0][..], Some(480)),
            (&[3 << 3], Some(2_880)),
            (&[13 << 3], Some(960)),
            (&[16 << 3], Some(120)),
            (&[31 << 3], Some(960)),
            (&[31 << 3 | 1], Some(1_920)),
            (&[31 << 3 | 3, 0x86], Some(5_760)),
            (&[31 << 3 | 3, 7], None),
            (&[31 << 3 | 3, 0], None),
            (&[31 << 3 | 3], None),
            (&[], None),
        ] {
            assert_eq!(packet_len(packet), expected, "{packet:x?}");
        }
        let head = Head::parse(b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0").expect("the header is valid");
        assert_eq!(silence(&head).and_then(|packet| packet_len(&packet)), Some(960));
    }

    #[test]
    fn headers_are_the_same_after_a_box() {
        let stereo = b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\xFE\xFF\0".as_slice();
        let surround = b"OpusHead\x01\x06\x38\x01\x80\xBB\0\0\0\0\x01\x04\x02\0\x04\x01\x02\x03\x05".as_slice();
        for data in [stereo, surround] {
            let head = Head::parse(data).expect("the header is valid");
            assert_eq!(head.pre_skip, 312);
            assert_eq!(head.to_bytes(), data);
            let mut bytes = Vec::new();
            head.put_box(&mut bytes);
            assert_eq!(Head::from_box(&bytes[BOX_HEADER_LEN..]), Some(head));
            for len in 0..data.len() {
                assert_eq!(Head::parse(&data[..len]), None, "{len}");
                assert!(len < BOX_HEADER_LEN || Head::from_box(&bytes[BOX_HEADER_LEN..len]).is_none());
            }
        }
        for (at, value) in [(0, b'o'), (8, 16), (9, 0), (9, 3)] {
            let mut damaged = stereo.to_vec();
            damaged[at] = value;
            assert_eq!(Head::parse(&damaged), None, "{at}");
        }
    }
}
