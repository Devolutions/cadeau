//! Chooses which parts of a packet are encrypted: what a reader needs to find the frames and their headers stays clear.

use super::modes::{Subsample, BLOCK_LEN};
use crate::boxes::kind;
use crate::file::{CodecName, MediaKind, SampleEntry};

/// How much stays clear at the start of the data of a picture, which is where its header is.
///
/// Headers have no fixed size. Those of usual encoders are shorter, and a few bytes more tell nothing about the picture.
const HEADER_LEN: usize = 32;

/// How to find the headers in the packets of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Structure {
    /// Units with their size before them, which has this many bytes.
    H264(usize),
    Hevc(usize),
    Vvc(usize),
    Av1,
    Vp8,
    Vp9,
    /// Everything is encrypted.
    Unknown,
}

impl Structure {
    pub(super) fn of(entry: &SampleEntry) -> Self {
        if entry.kind() != MediaKind::Video {
            return Self::Unknown;
        }
        let config = entry.config_box();
        let size_len = |config: (_, &[u8]), kind, offset: usize, shift: u32| {
            let byte = *config.1.get(offset).filter(|_| config.0 == kind)?;
            Some(usize::from(byte >> shift & 3) + 1)
        };
        let units = match entry.codec() {
            CodecName::H264 => config
                .and_then(|config| size_len(config, kind::AVCC, 4, 0))
                .map(Self::H264),
            CodecName::Hevc => config
                .and_then(|config| size_len(config, *b"hvcC", 21, 0))
                .map(Self::Hevc),
            CodecName::Vvc => config
                .and_then(|config| size_len(config, *b"vvcC", 4, 1))
                .map(Self::Vvc),
            CodecName::Av1 => Some(Self::Av1),
            CodecName::Vp8 => Some(Self::Vp8),
            CodecName::Vp9 => Some(Self::Vp9),
            _ => None,
        };
        units.unwrap_or(Self::Unknown)
    }

    /// Returns the parts of a packet, or nothing if all of it must be encrypted. This is also the case when the packet is not valid.
    pub(super) fn split(self, data: &[u8]) -> Vec<Subsample> {
        let mut parts = Parts::default();
        let result = match self {
            Self::H264(size_len) => split_units(data, size_len, &mut parts, |header| {
                (1..=5).contains(&(header[0] & 0x1F))
            }),
            Self::Hevc(size_len) => split_units(data, size_len, &mut parts, |header| header[0] >> 1 & 0x3F < 32),
            Self::Vvc(size_len) => split_units(data, size_len, &mut parts, |header| {
                header.get(1).is_some_and(|byte| byte >> 3 < 12)
            }),
            Self::Av1 => split_av1(data, &mut parts),
            Self::Vp8 => {
                parts.push_picture(data.len());
                Some(())
            }
            Self::Vp9 => split_vp9(data, &mut parts),
            Self::Unknown => None,
        };
        result.map_or_else(Vec::new, |()| parts.finish())
    }
}

/// The parts of a packet up to some point.
#[derive(Default)]
struct Parts {
    parts: Vec<Subsample>,
    /// Clear bytes that come next.
    clear: usize,
}

impl Parts {
    fn push_clear(&mut self, len: usize) {
        self.clear += len;
    }

    /// Adds a picture, or a part of it, which starts with its header. What is encrypted is a number of whole blocks, as most players need.
    fn push_picture(&mut self, len: usize) {
        let encrypted = len.saturating_sub(HEADER_LEN) / BLOCK_LEN * BLOCK_LEN;
        self.push_clear(len - encrypted);
        if encrypted > 0 {
            self.add(encrypted);
        }
    }

    fn add(&mut self, encrypted: usize) {
        let largest = usize::from(u16::MAX);
        while self.clear > largest {
            self.clear -= largest;
            self.parts.push(Subsample {
                clear: u16::MAX,
                encrypted: 0,
            });
        }
        self.parts.push(Subsample {
            clear: u16::try_from(self.clear).unwrap_or(0),
            // Packets are smaller than 4 GiB.
            encrypted: u32::try_from(encrypted).unwrap_or(0),
        });
        self.clear = 0;
    }

    fn finish(mut self) -> Vec<Subsample> {
        if self.clear > 0 {
            self.add(0);
        }
        self.parts
    }
}

/// Splits a packet of units that have their size before them. `is_picture` gets the start of a unit.
fn split_units(mut data: &[u8], size_len: usize, parts: &mut Parts, is_picture: impl Fn(&[u8]) -> bool) -> Option<()> {
    while !data.is_empty() {
        let size = data.get(..size_len)?;
        let size = size.iter().fold(0usize, |size, byte| size << 8 | usize::from(*byte));
        let unit = data.get(size_len..)?.get(..size)?;
        parts.push_clear(size_len);
        if !unit.is_empty() && is_picture(unit) {
            parts.push_picture(size);
        } else {
            parts.push_clear(size);
        }
        data = &data[size_len + size..];
    }
    Some(())
}

fn split_av1(mut data: &[u8], parts: &mut Parts) -> Option<()> {
    const TILE_GROUP: u8 = 4;
    const FRAME: u8 = 6;
    const HAS_EXTENSION: u8 = 4;
    const HAS_SIZE: u8 = 2;

    while let Some(header) = data.first() {
        let mut start = 1 + usize::from(header & HAS_EXTENSION != 0);
        let size = if header & HAS_SIZE != 0 {
            let mut value = 0u64;
            for number in 0..8 {
                let byte = *data.get(start)?;
                start += 1;
                value |= u64::from(byte & 0x7F) << (7 * number);
                if byte & 0x80 == 0 {
                    break;
                }
            }
            usize::try_from(value).ok()?
        } else {
            data.len().checked_sub(start)?
        };
        let end = start.checked_add(size).filter(|end| *end <= data.len())?;
        parts.push_clear(start);
        if matches!(header >> 3 & 0xF, TILE_GROUP | FRAME) {
            parts.push_picture(size);
        } else {
            parts.push_clear(size);
        }
        data = &data[end..];
    }
    Some(())
}

/// A packet is a frame, or several ones with their sizes at the end.
fn split_vp9(data: &[u8], parts: &mut Parts) -> Option<()> {
    let marker = *data.last()?;
    let size_len = usize::from(marker >> 3 & 3) + 1;
    let index_len = 2 + size_len * (usize::from(marker & 7) + 1);
    let index_start = data.len().checked_sub(index_len);
    let index = index_start.and_then(|start| Some((start, data.get(start..)?)));
    let index = index.filter(|(_, index)| marker & 0xE0 == 0xC0 && index[0] == marker);
    let Some((mut left, index)) = index else {
        parts.push_picture(data.len());
        return Some(());
    };
    for size in index[1..index_len - 1].chunks_exact(size_len) {
        let size = size
            .iter()
            .rev()
            .fold(0usize, |size, byte| size << 8 | usize::from(*byte));
        left = left.checked_sub(size)?;
        parts.push_picture(size);
    }
    parts.push_clear(left + index_len);
    Some(())
}
