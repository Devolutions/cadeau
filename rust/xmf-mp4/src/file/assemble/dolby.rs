//! AC-3, E-AC-3 and TrueHD: a file describes them with what the header of their packets has.
//!
//! This follows ETSI TS 102 366 for AC-3 and E-AC-3, and "Dolby TrueHD bitstreams within the ISO base media file format".

/// Samples of a block of sound, for each channel.
const BLOCK_LEN: u32 = 256;

/// Most independent streams of a packet.
const MAX_STREAMS: usize = 8;

/// Reads integers of a few bits.
#[derive(Debug, Clone, Copy)]
struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn read(&mut self, count: usize) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = self.bytes.get(self.position / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.position % 8) & 1);
            self.position += 1;
        }
        Some(value)
    }

    fn read_flag(&mut self) -> Option<bool> {
        self.read(1).map(|bit| bit == 1)
    }
}

/// Writes integers of a few bits.
#[derive(Debug, Default)]
struct BitWriter {
    bytes: Vec<u8>,
    len: usize,
}

impl BitWriter {
    fn write(&mut self, count: usize, value: u32) {
        for bit in (0..count).rev() {
            if self.len % 8 == 0 {
                self.bytes.push(0);
            }
            if let Some(last) = self.bytes.last_mut() {
                *last |= u8::from(value >> bit & 1 == 1) << (7 - self.len % 8);
            }
            self.len += 1;
        }
    }
}

fn starts_a_frame(packet: &[u8]) -> bool {
    packet.starts_with(&[0x0B, 0x77])
}

/// Returns the content of a `dac3` box, or `None` if the packet is not one of AC-3.
pub(super) fn ac3_config(packet: &[u8]) -> Option<Vec<u8>> {
    const LAST_VERSION: u32 = 10;

    if !starts_a_frame(packet) {
        return None;
    }
    let mut bits = Bits::new(packet.get(4..)?);
    let (rate, size) = (bits.read(2)?, bits.read(6)?);
    let (version, mode) = (bits.read(5)?, bits.read(3)?);
    let channels = bits.read(3)?;
    if rate == 3 || size >= 38 || version > LAST_VERSION {
        return None;
    }
    let has_centre = channels & 1 == 1 && channels != 1;
    let has_surround = channels & 4 == 4;
    // How loud these channels are once mixed, or how the two channels were encoded.
    let skipped = 2 * (usize::from(has_centre) + usize::from(has_surround) + usize::from(channels == 2));
    bits.read(skipped)?;
    let has_low = bits.read(1)?;
    let mut config = BitWriter::default();
    for (count, value) in [
        (2, rate),
        (5, version),
        (3, mode),
        (3, channels),
        (1, has_low),
        (5, size / 2),
        (5, 0),
    ] {
        config.write(count, value);
    }
    Some(config.bytes)
}

/// What the header of a frame of E-AC-3 tells.
#[derive(Debug, Clone, Copy)]
struct Frame {
    len: usize,
    /// Whether it only has more channels for the previous one.
    is_dependent: bool,
    rate_code: u32,
    sample_rate: u32,
    block_count: u32,
    version: u32,
    channels: u32,
    has_low: u32,
    /// Which channels a dependent frame has, if it tells it.
    channel_map: u32,
}

impl Frame {
    fn parse(bytes: &[u8]) -> Option<Self> {
        const VERSIONS: std::ops::RangeInclusive<u32> = 11..=16;
        const DEPENDENT: u32 = 1;
        const RATES: [u32; 3] = [48_000, 44_100, 32_000];

        if !starts_a_frame(bytes) {
            return None;
        }
        let mut bits = Bits::new(&bytes[2..]);
        let kind = bits.read(2)?;
        bits.read(3)?;
        let len = 2 * (usize::try_from(bits.read(11)?).ok()? + 1);
        let rate_code = bits.read(2)?;
        let blocks_code = bits.read(2)?;
        let (sample_rate, block_count) = match rate_code {
            // The rates are then half the usual ones.
            3 => (RATES.get(usize::try_from(blocks_code).ok()?)? / 2, 6),
            _ => {
                let rate = RATES.get(usize::try_from(rate_code).ok()?)?;
                (*rate, [1, 2, 3, 6][usize::try_from(blocks_code).ok()?])
            }
        };
        let (channels, has_low) = (bits.read(3)?, bits.read(1)?);
        let version = bits.read(5)?;
        // The loudness, for each of the two programs that the mode 0 has.
        for _ in 0..if channels == 0 { 2 } else { 1 } {
            bits.read(5)?;
            if bits.read_flag()? {
                bits.read(8)?;
            }
        }
        let is_dependent = kind == DEPENDENT;
        let has_map = is_dependent && bits.read_flag()?;
        let channel_map = if has_map { bits.read(16)? } else { 0 };
        (VERSIONS.contains(&version) && kind != 3).then_some(Self {
            len,
            is_dependent,
            rate_code,
            sample_rate,
            block_count,
            version,
            channels,
            has_low,
            channel_map,
        })
    }

    /// Returns the channels of a dependent frame in the form that the box has.
    fn extra_channels(&self) -> u32 {
        /// Bit of the map, from the highest one, and bit of the box, from the lowest one.
        const PAIRS: [(u32, u32); 9] = [
            (5, 0),
            (6, 1),
            (7, 2),
            (8, 3),
            (9, 4),
            (10, 5),
            (11, 6),
            (12, 7),
            (15, 8),
        ];
        let has = |bit: u32| self.channel_map >> (15 - bit) & 1;
        PAIRS.iter().fold(0, |map, (from, to)| map | has(*from) << to)
    }
}

/// Returns the content of a `dec3` box, or `None` if the packet is not one of E-AC-3.
pub(super) fn eac3_config(packet: &[u8]) -> Option<Vec<u8>> {
    const MAX_RATE: u64 = (1 << 13) - 1;

    /// An independent stream, and those that add channels to it.
    struct Stream {
        frame: Frame,
        dependent_count: u32,
        extra_channels: u32,
    }

    let mut streams: Vec<Stream> = Vec::new();
    let mut rest = packet;
    let mut total_len = 0u64;
    while let Some(frame) = Frame::parse(rest) {
        let is_full = streams.len() == MAX_STREAMS;
        match streams.last_mut() {
            Some(stream) if frame.is_dependent => {
                stream.dependent_count = (stream.dependent_count + 1).min(15);
                stream.extra_channels |= frame.extra_channels();
            }
            None if frame.is_dependent => return None,
            _ if is_full => break,
            _ => streams.push(Stream {
                frame,
                dependent_count: 0,
                extra_channels: 0,
            }),
        }
        total_len += frame.len as u64;
        rest = rest.get(frame.len..).unwrap_or_default();
    }
    let first = streams.first()?.frame;
    // A packet can have the blocks of several frames of the same stream, which is then there several times.
    let frames = u32::try_from(streams.len()).unwrap_or(1);
    let samples = match first.block_count {
        6 => 6 * BLOCK_LEN,
        count => (count * BLOCK_LEN * frames).min(6 * BLOCK_LEN),
    };
    if first.block_count < 6 {
        streams.truncate(1);
    }
    let kilobits = total_len * 8 * u64::from(first.sample_rate) / u64::from(samples) / 1000;
    let mut config = BitWriter::default();
    config.write(13, u32::try_from(kilobits.min(MAX_RATE)).unwrap_or(0));
    config.write(3, u32::try_from(streams.len() - 1).unwrap_or(0));
    for Stream {
        frame,
        dependent_count,
        extra_channels,
    } in &streams
    {
        for (count, value) in [
            (2, frame.rate_code),
            (5, frame.version),
            (2, 0),
            (3, 0), // The main sound.
            (3, frame.channels),
            (1, frame.has_low),
            (3, 0),
            (4, *dependent_count),
        ] {
            config.write(count, value);
        }
        if *dependent_count > 0 {
            config.write(9, *extra_channels);
        } else {
            config.write(1, 0);
        }
    }
    Some(config.bytes)
}

/// Returns the content of a `dmlp` box, or `None` if the packet has no header of TrueHD.
pub(super) fn truehd_config(packet: &[u8]) -> Option<Vec<u8>> {
    const MAJOR_SYNC: [u8; 4] = [0xF8, 0x72, 0x6F, 0xBA];

    let header = packet.get(4..)?.strip_prefix(&MAJOR_SYNC)?;
    let (format, rate) = (header.get(..4)?, header.get(10..12)?);
    // The first bit tells whether the rate changes, and the last one is reserved.
    let rate = u16::from_be_bytes([rate[0], rate[1]]) << 1;
    Some([format, &rate.to_be_bytes(), &[0; 4]].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_of_ac3_become_a_box() {
        // 48 kHz, 384 kb/s, 5.1 channels.
        let packet = [0x0B, 0x77, 0, 0, 0x1C, 0x40, 0xE1, 0xDE];
        assert_eq!(ac3_config(&packet).as_deref(), Some(&[0x10, 0x3D, 0xC0][..]));
        for len in 0..7 {
            assert_eq!(ac3_config(&packet[..len]), None, "{len}");
        }
        assert_eq!(ac3_config(&[0x0B, 0x77, 0, 0, 0xFF, 0x40, 0xE1, 0xDE]), None);
        assert_eq!(ac3_config(&[0x0B, 0x78, 0, 0, 0x1C, 0x40, 0xE1, 0xDE]), None);
    }

    /// Makes a frame of E-AC-3 with six blocks.
    fn frame(kind: u32, channels: u32, len: usize, map: Option<u32>) -> Vec<u8> {
        let mut bits = BitWriter::default();
        let size = u32::try_from(len / 2 - 1).expect("the frame is small");
        for (count, value) in [
            (16, 0x0B77),
            (2, kind),
            (3, 0),
            (11, size),
            (2, 0),
            (2, 3),
            (3, channels),
            (1, 1),
            (5, 16),
            (5, 27),
            (1, 1),
            (8, 0x55),
        ] {
            bits.write(count, value);
        }
        if kind == 1 {
            bits.write(1, u32::from(map.is_some()));
            map.into_iter().for_each(|map| bits.write(16, map));
        }
        bits.bytes.resize(len, 0);
        bits.bytes
    }

    #[test]
    fn headers_of_eac3_become_a_box() {
        // 5.1 channels at 256 kb/s: 1024 bytes each 32 ms.
        let packet = frame(0, 7, 1024, None);
        let config = eac3_config(&packet).expect("the packet is valid");
        assert_eq!(config, [0x08, 0x00, 0x20, 0x0F, 0x00]);
        // Two more channels, behind.
        let packet = [packet, frame(1, 2, 512, Some(1 << 9))].concat();
        let config = eac3_config(&packet).expect("the packet is valid");
        assert_eq!(config, [0x0C, 0x00, 0x20, 0x0F, 0x02, 0x02]);
        assert_eq!(eac3_config(&frame(1, 2, 512, None)), None);
        for len in 0..packet.len() {
            let _ = eac3_config(&packet[..len]);
        }
    }

    #[test]
    fn headers_of_truehd_become_a_box() {
        let packet = [
            0, 0, 0, 0, 0xF8, 0x72, 0x6F, 0xBA, 1, 2, 3, 4, 0xB7, 0x52, 0, 0, 0, 0, 0x81, 0x23,
        ];
        let config = truehd_config(&packet).expect("the packet is valid");
        assert_eq!(config, [1, 2, 3, 4, 2, 0x46, 0, 0, 0, 0]);
        for len in 0..packet.len() {
            assert_eq!(truehd_config(&packet[..len]), None, "{len}");
        }
    }
}
