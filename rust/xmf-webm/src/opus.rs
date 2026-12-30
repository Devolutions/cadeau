//! What cutting and joining sound needs to know about Opus: how long packets are, and the header of the stream.
//!
//! This follows RFC 6716 for the packets, and RFC 7845 for the header.

/// Samples per second of the times of Opus, whatever the sampling frequency of the sound was.
const RATE: u64 = 48_000;

const NS_PER_SECOND: u64 = 1_000_000_000;

/// Longest packet, in samples: 120 ms.
const MAX_PACKET_LEN: u64 = 5_760;

/// Sound to decode before it is right, unless the track tells it.
pub(crate) const DEFAULT_PRE_ROLL_NS: u64 = 80_000_000;

/// How many bytes at the start of a packet tell its duration.
pub(crate) const START_LEN: usize = 2;

/// Duration of one frame of [`silence`].
pub(crate) const SILENT_FRAME_NS: i64 = 20_000_000;

/// Frames in the longest packet of [`silence`].
pub(crate) const MAX_SILENT_FRAMES: u8 = 6;

/// Returns the duration of a packet from its first bytes, or `None` if it is not valid.
pub(crate) fn packet_duration_ns(packet: &[u8]) -> Option<u64> {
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
        _ => u64::from(packet.get(1)? & 0x3F),
    };
    let len = frame_len * count;
    (len > 0 && len <= MAX_PACKET_LEN).then(|| len * NS_PER_SECOND / RATE)
}

/// Makes a packet of silence, of up to 6 frames of 20 ms.
pub(crate) fn silence(is_stereo: bool, frame_count: u8) -> Vec<u8> {
    /// A frame that only has the flag of silence.
    const FRAME: [u8; 2] = [0xFF, 0xFE];
    /// CELT, for the whole bandwidth, 20 ms.
    const MODE: u8 = 31 << 3;
    /// Any number of frames, all of the same size.
    const SEVERAL_FRAMES: u8 = 3;

    let mut packet = vec![MODE | u8::from(is_stereo) << 2];
    if frame_count > 1 {
        packet[0] |= SEVERAL_FRAMES;
        packet.push(frame_count);
    }
    for _ in 0..frame_count {
        packet.extend(FRAME);
    }
    packet
}

/// Header of a stream, which is the codec private data of its track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Head(Vec<u8>);

impl Head {
    const LEN: usize = 19;
    const CHANNELS: usize = 9;
    const PRE_SKIP: usize = 10;
    const GAIN: usize = 16;
    const MAPPING: usize = 18;

    pub(crate) fn parse(data: &[u8]) -> Option<Self> {
        let is_valid = data.len() >= Self::LEN && data.starts_with(b"OpusHead") && data[Self::CHANNELS] > 0;
        is_valid.then(|| Self(data.to_vec()))
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    pub(crate) fn is_stereo(&self) -> bool {
        self.0[Self::CHANNELS] == 2
    }

    /// Makes the decoder drop more sound at the start. Returns `None` if this is too much.
    pub(crate) fn with_more_pre_skip(mut self, duration_ns: u64) -> Option<Self> {
        let more = (duration_ns.checked_mul(RATE)? + NS_PER_SECOND / 2) / NS_PER_SECOND;
        let old = u16::from_le_bytes([self.0[Self::PRE_SKIP], self.0[Self::PRE_SKIP + 1]]);
        let pre_skip = u16::try_from(u64::from(old) + more).ok()?;
        self.0[Self::PRE_SKIP..][..2].copy_from_slice(&pre_skip.to_le_bytes());
        Some(self)
    }

    /// Returns whether the channels are the usual ones: one, or left and right. Any packet can then be decoded as mono or as
    /// stereo.
    pub(crate) fn has_simple_channels(&self) -> bool {
        self.0[Self::MAPPING] == 0 && self.0[Self::CHANNELS] <= 2
    }

    /// Returns a header for a stream that also has the packets of `other`, or `None` if there is none.
    ///
    /// The delay stays the same.
    pub(crate) fn join(mut self, other: &Self) -> Option<Self> {
        if self.0[Self::GAIN..Self::MAPPING] != other.0[Self::GAIN..Self::MAPPING] {
            return None;
        }
        if self.has_simple_channels() && other.has_simple_channels() {
            self.0[Self::CHANNELS] = self.0[Self::CHANNELS].max(other.0[Self::CHANNELS]);
            return Some(self);
        }
        let layout = |head: &Self| (head.0[Self::CHANNELS], head.0[Self::MAPPING..].to_vec());
        (layout(&self) == layout(other)).then_some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn packets_have_the_duration_of_their_frames() {
        for (packet, expected) in [
            (&[0x00, 0][..], Some(10 * MS)),
            (&[3 << 3], Some(60 * MS)),
            (&[13 << 3], Some(20 * MS)),
            (&[16 << 3], Some(5 * MS / 2)),
            (&[31 << 3], Some(20 * MS)),
            (&[31 << 3 | 1], Some(40 * MS)),
            (&[31 << 3 | 3, 0x86], Some(120 * MS)),
            (&[31 << 3 | 3, 7], None),
            (&[31 << 3 | 3, 0], None),
            (&[31 << 3 | 3], None),
            (&[], None),
        ] {
            assert_eq!(packet_duration_ns(packet), expected, "{packet:x?}");
        }
        assert_eq!(packet_duration_ns(&silence(true, 1)), Some(20 * MS));
        assert_eq!(packet_duration_ns(&silence(false, MAX_SILENT_FRAMES)), Some(120 * MS));
    }

    #[test]
    fn headers_change_only_where_needed() {
        let data = *b"OpusHead\x01\x01\x38\x01\x80\xBB\0\0\0\0\0";
        let head = Head::parse(&data).expect("the header is valid");
        let longer = head.clone().with_more_pre_skip(80 * MS).expect("the delay is short");
        assert_eq!(longer.0[10..12], (312u16 + 3_840).to_le_bytes());
        assert_eq!(head.clone().with_more_pre_skip(1_400 * MS), None);

        let mut stereo = data;
        stereo[9] = 2;
        let stereo = Head::parse(&stereo).expect("the header is valid");
        assert_eq!(
            longer.join(&stereo).map(|head| (head.is_stereo(), head.0[10])),
            Some((true, 0x38))
        );
        let mut loud = data;
        loud[17] = 1;
        assert_eq!(head.join(&Head::parse(&loud).expect("the header is valid")), None);
        assert_eq!(Head::parse(&data[..18]), None);
    }
}
