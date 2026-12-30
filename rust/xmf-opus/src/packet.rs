//! The layout of the packets.

use crate::range::MAX_FRAME_BYTES;
use crate::{Bandwidth, DecodeError};

/// The most frames in a packet.
pub(crate) const MAX_FRAMES: usize = 48;
/// The most samples of a packet, at 48 kHz. This is 120 ms.
pub(crate) const MAX_PACKET_LEN: usize = 5760;

/// Which parts of the codec a frame uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Low bitrates, for voices.
    Silk,
    /// SILK up to 8 kHz, and CELT above.
    Hybrid,
    Celt,
}

/// What the first byte of a packet says about its frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Configuration {
    pub(crate) mode: Mode,
    pub(crate) bandwidth: Bandwidth,
    /// Samples of a frame at 48 kHz.
    pub(crate) frame_len: usize,
    pub(crate) channels: usize,
}

impl Configuration {
    pub(crate) fn from_byte(byte: u8) -> Self {
        let duration = usize::from(byte >> 3 & 3);
        let (mode, bandwidth, frame_len) = if byte & 0x80 != 0 {
            let bandwidth = match byte >> 5 & 3 {
                0 => Bandwidth::Narrow,
                1 => Bandwidth::Wide,
                2 => Bandwidth::SuperWide,
                _ => Bandwidth::Full,
            };
            (Mode::Celt, bandwidth, 120 << duration)
        } else if byte & 0x60 == 0x60 {
            let bandwidth = if byte & 0x10 != 0 {
                Bandwidth::Full
            } else {
                Bandwidth::SuperWide
            };
            (Mode::Hybrid, bandwidth, 480 << (duration & 1))
        } else {
            let bandwidth = match byte >> 5 & 3 {
                0 => Bandwidth::Narrow,
                1 => Bandwidth::Medium,
                _ => Bandwidth::Wide,
            };
            (
                Mode::Silk,
                bandwidth,
                if duration == 3 { 2880 } else { 480 << duration },
            )
        };
        Self {
            mode,
            bandwidth,
            frame_len,
            channels: if byte & 4 != 0 { 2 } else { 1 },
        }
    }

    /// The first byte of a packet, without the number of frames.
    pub(crate) fn to_byte(self) -> u8 {
        let bandwidth = self.bandwidth as u8;
        let duration = (self.frame_len / 120).ilog2() as u8;
        let bits = match self.mode {
            Mode::Silk => bandwidth << 5 | if self.frame_len == 2880 { 3 } else { duration - 2 } << 3,
            Mode::Hybrid => 0x60 | (bandwidth - Bandwidth::SuperWide as u8) << 4 | (duration - 2) << 3,
            Mode::Celt => 0x80 | bandwidth.saturating_sub(1) << 5 | duration << 3,
        };
        bits | u8::from(self.channels == 2) << 2
    }
}

/// Writes a packet, and returns its length, or none if `out` is too short.
///
/// With `pad`, the packet fills `out`.
pub(crate) fn write(toc: u8, frames: &[&[u8]], out: &mut [u8], pad: bool) -> Option<usize> {
    let sizes_len = |frames: &[&[u8]]| {
        frames
            .iter()
            .map(|frame| 1 + usize::from(frame.len() >= 252))
            .sum::<usize>()
    };
    let data_len = frames.iter().map(|frame| frame.len()).sum::<usize>();
    let same = frames.iter().all(|frame| frame.len() == frames[0].len());
    let sized = if same { &[] } else { &frames[..frames.len() - 1] };
    let mut len = 1 + sizes_len(sized) + data_len;
    let mut header = [0; 2];
    let mut header_len = 1;
    let mut padding = 0;
    header[0] = toc | if frames.len() == 1 { 0 } else { 1 + u8::from(!same) };
    if frames.len() > 2 || (pad && len < out.len()) {
        len += 1;
        header = [toc | 3, frames.len() as u8 | if same { 0 } else { 0x80 }];
        header_len = 2;
        if pad {
            padding = out.len().checked_sub(len)?;
            header[1] |= if padding > 0 { 0x40 } else { 0 };
        }
    }
    let out = out.get_mut(..len + padding)?;
    let mut position = 0;
    let mut put = |data: &[u8]| {
        out[position..position + data.len()].copy_from_slice(data);
        position += data.len();
    };
    put(&header[..header_len]);
    if padding > 0 {
        for _ in 0..(padding - 1) / 255 {
            put(&[255]);
        }
        put(&[((padding - 1) % 255) as u8]);
    }
    for frame in sized {
        let size = frame.len();
        if size < 252 {
            put(&[size as u8]);
        } else {
            let first = 252 + (size & 3);
            put(&[first as u8, ((size - first) >> 2) as u8]);
        }
    }
    for frame in frames {
        put(frame);
    }
    out[position..].fill(0);
    Some(len + padding)
}

/// The frames of a packet.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Packet<'a> {
    pub(crate) configuration: Configuration,
    frames: [&'a [u8]; MAX_FRAMES],
    count: usize,
}

impl<'a> Packet<'a> {
    pub(crate) fn parse(data: &'a [u8]) -> Result<Self, DecodeError> {
        let (&first, mut rest) = data.split_first().ok_or(DecodeError::InvalidPacket)?;
        let configuration = Configuration::from_byte(first);
        let mut sizes = [0; MAX_FRAMES];
        let count;
        match first & 3 {
            0 => {
                count = 1;
                sizes[0] = rest.len();
            }
            1 => {
                if rest.len() % 2 != 0 {
                    return Err(DecodeError::InvalidPacket);
                }
                count = 2;
                sizes[..2].fill(rest.len() / 2);
            }
            2 => {
                count = 2;
                sizes[0] = read_size(&mut rest)?;
                sizes[1] = rest.len().checked_sub(sizes[0]).ok_or(DecodeError::InvalidPacket)?;
            }
            _ => {
                let flags = read_byte(&mut rest)?;
                count = usize::from(flags & 0x3f);
                if count == 0 || configuration.frame_len * count > MAX_PACKET_LEN {
                    return Err(DecodeError::InvalidPacket);
                }
                if flags & 0x40 != 0 {
                    let mut padding = 0;
                    loop {
                        let byte = usize::from(read_byte(&mut rest)?);
                        padding += byte.min(254);
                        if byte != 255 {
                            break;
                        }
                    }
                    let len = rest.len().checked_sub(padding).ok_or(DecodeError::InvalidPacket)?;
                    rest = &rest[..len];
                }
                if flags & 0x80 != 0 {
                    let mut total = 0;
                    for size in &mut sizes[..count - 1] {
                        *size = read_size(&mut rest)?;
                        total += *size;
                    }
                    sizes[count - 1] = rest.len().checked_sub(total).ok_or(DecodeError::InvalidPacket)?;
                } else {
                    if rest.len() % count != 0 {
                        return Err(DecodeError::InvalidPacket);
                    }
                    sizes[..count].fill(rest.len() / count);
                }
            }
        }
        // The other sizes cannot be larger.
        if sizes[count - 1] > MAX_FRAME_BYTES {
            return Err(DecodeError::InvalidPacket);
        }
        let mut frames: [&[u8]; MAX_FRAMES] = [&[]; MAX_FRAMES];
        for (frame, &size) in frames.iter_mut().zip(&sizes[..count]) {
            let (data, after) = rest.split_at(size);
            *frame = data;
            rest = after;
        }
        Ok(Self {
            configuration,
            frames,
            count,
        })
    }

    pub(crate) fn frames(&self) -> &[&'a [u8]] {
        &self.frames[..self.count]
    }

    /// Samples at 48 kHz.
    pub(crate) fn len(&self) -> usize {
        self.count * self.configuration.frame_len
    }
}

fn read_byte(data: &mut &[u8]) -> Result<u8, DecodeError> {
    let (&byte, rest) = data.split_first().ok_or(DecodeError::InvalidPacket)?;
    *data = rest;
    Ok(byte)
}

fn read_size(data: &mut &[u8]) -> Result<usize, DecodeError> {
    let first = usize::from(read_byte(data)?);
    Ok(if first < 252 {
        first
    } else {
        4 * usize::from(read_byte(data)?) + first
    })
}

/// The duration of a packet, in samples at 48 kHz.
///
/// # Errors
///
/// Fails when the data is not an Opus packet.
pub fn packet_len(packet: &[u8]) -> Result<usize, DecodeError> {
    Packet::parse(packet).map(|packet| packet.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(data: &[u8]) -> Result<Vec<usize>, DecodeError> {
        Packet::parse(data).map(|packet| packet.frames().iter().map(|frame| frame.len()).collect())
    }

    #[test]
    fn layouts() {
        assert_eq!(sizes(&[0xf8]), Ok(vec![0]));
        assert_eq!(sizes(&[0xf8, 1, 2]), Ok(vec![2]));
        assert_eq!(sizes(&[0xf9, 1, 2, 3, 4]), Ok(vec![2, 2]));
        assert_eq!(sizes(&[0xfa, 1, 2, 3, 4]), Ok(vec![1, 2]));
        assert_eq!(sizes(&[0xfb, 3, 1, 2, 3]), Ok(vec![1, 1, 1]));
        // Two bytes of padding, and frames of different sizes
        assert_eq!(sizes(&[0xfb, 0xc3, 2, 2, 0, 1, 2, 3, 0, 0]), Ok(vec![2, 0, 1]));
    }

    #[test]
    fn invalid_layouts() {
        for data in [
            &[][..],
            &[0xf9, 1],
            &[0xfa],
            &[0xfa, 252],
            &[0xfa, 3, 1, 2],
            &[0xfb],
            &[0xfb, 0],
            &[0xfb, 2, 1],
            // 140 ms
            &[0xfb, 7],
            &[0xfb, 0x41],
            &[0xfb, 0x41, 255],
            &[0xfb, 0x41, 3, 1, 2],
            &[0xfb, 0x83, 1],
            &[0xfb, 0x82, 5, 1],
        ] {
            assert_eq!(sizes(data), Err(DecodeError::InvalidPacket), "{data:?}");
        }
        assert_eq!(sizes(&[0xf8; 1277]), Err(DecodeError::InvalidPacket));
    }

    #[test]
    fn durations() {
        for (byte, len) in [
            (0x00, 480),
            (0x18, 2880),
            (0x60, 480),
            (0x78, 960),
            (0x80, 120),
            (0xf8, 960),
        ] {
            assert_eq!(packet_len(&[byte]), Ok(len));
            assert_eq!(packet_len(&[byte | 1]), Ok(2 * len));
        }
    }
}
