use crate::error::{corrupt, Result};

/// Type of a NAL unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    Slice,
    IdrSlice,
    SequenceSet,
    PictureSet,
    /// Slices of a stream in several partitions, that this decoder does not support.
    Partition,
    /// Messages, which can say that the decoder can start at the next picture.
    Messages,
    /// Anything that does not change the pictures: delimiters, layers of other profiles.
    Other,
}

/// A NAL unit, still with its emulation prevention bytes.
#[derive(Debug, Clone, Copy)]
pub struct Unit<'a> {
    pub kind: UnitKind,
    /// `nal_ref_idc`: 0 if the picture is not used as a reference.
    pub reference_level: u8,
    /// The data after the header.
    pub data: &'a [u8],
}

impl<'a> Unit<'a> {
    /// `unit` starts with the header. Returns `None` if it is empty.
    pub fn new(unit: &'a [u8]) -> Option<Self> {
        let (&header, data) = unit.split_first()?;
        let kind = match header & 31 {
            1 => UnitKind::Slice,
            5 => UnitKind::IdrSlice,
            6 => UnitKind::Messages,
            7 => UnitKind::SequenceSet,
            8 => UnitKind::PictureSet,
            2..=4 => UnitKind::Partition,
            _ => UnitKind::Other,
        };
        Some(Self {
            kind,
            reference_level: (header >> 5) & 3,
            data,
        })
    }
}

/// How the NAL units follow each other in a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// Annex B: a start code before each unit.
    StartCodes,
    /// As in MP4 files: the size of each unit before it, in this number of bytes (1 to 4).
    Sizes(u8),
}

/// The NAL units of a packet, headers included.
#[derive(Debug, Clone)]
pub struct Units<'a> {
    rest: &'a [u8],
    framing: Framing,
}

impl<'a> Units<'a> {
    pub fn new(packet: &'a [u8], framing: Framing) -> Self {
        let rest = match framing {
            Framing::StartCodes => match find_start_code(packet) {
                Some(at) => &packet[at + 3..],
                None => &[],
            },
            Framing::Sizes(_) => packet,
        };
        Self { rest, framing }
    }
}

impl<'a> Iterator for Units<'a> {
    type Item = Result<&'a [u8]>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let rest = core::mem::take(&mut self.rest);
        match self.framing {
            Framing::StartCodes => {
                let unit = match find_start_code(rest) {
                    Some(at) => {
                        self.rest = &rest[at + 3..];
                        &rest[..at]
                    }
                    None => rest,
                };
                // Zeros after a unit are not a part of it.
                let len = unit.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
                Some(Ok(&unit[..len]))
            }
            Framing::Sizes(bytes) => {
                let split = |at: usize| (at <= rest.len()).then(|| rest.split_at(at));
                let Some((size, rest)) = split(usize::from(bytes)) else {
                    return Some(Err(corrupt("truncated size of a NAL unit")));
                };
                let size = size.iter().fold(0, |size, &byte| (size << 8) | usize::from(byte));
                if size > rest.len() {
                    return Some(Err(corrupt("NAL unit larger than its packet")));
                }
                let (unit, rest) = rest.split_at(size);
                self.rest = rest;
                Some(Ok(unit))
            }
        }
    }
}

/// Position of the next 0, 0, 1.
pub fn find_start_code(data: &[u8]) -> Option<usize> {
    let mut at = 2;
    while at < data.len() {
        if data[at] > 1 {
            at += 3;
        } else if data[at] == 1 && data[at - 1] == 0 && data[at - 2] == 0 {
            return Some(at - 2);
        } else {
            at += 1;
        }
    }
    None
}

/// An `avcC` box: the parameter sets of an MP4 track, and how its packets are made.
#[derive(Debug)]
pub struct Configuration<'a> {
    pub framing: Framing,
    /// The parameter sets, with their NAL unit headers.
    pub units: Vec<&'a [u8]>,
}

impl<'a> Configuration<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        const TRUNCATED: crate::DecodeError = corrupt("truncated AVC configuration");
        let [version, _profile, _compatibility, _level, size, rest @ ..] = data else {
            return Err(TRUNCATED);
        };
        if *version != 1 {
            return Err(corrupt("unknown version of the AVC configuration"));
        }
        let mut units = Vec::new();
        let mut rest = rest;
        for mask in [0x1f, 0xff] {
            let (&count, sets) = rest.split_first().ok_or(TRUNCATED)?;
            rest = sets;
            for _ in 0..count & mask {
                let [high, low, sets @ ..] = rest else {
                    return Err(TRUNCATED);
                };
                let len = usize::from(u16::from_be_bytes([*high, *low]));
                if len > sets.len() {
                    return Err(TRUNCATED);
                }
                let (unit, sets) = sets.split_at(len);
                units.push(unit);
                rest = sets;
            }
        }
        Ok(Self {
            framing: Framing::Sizes((size & 3) + 1),
            units,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(packet: &[u8], framing: Framing) -> Result<Vec<&[u8]>> {
        Units::new(packet, framing).collect()
    }

    #[test]
    fn splits_at_start_codes() {
        let packet = [9, 0, 0, 0, 1, 0x67, 5, 0, 0, 1, 0x68, 0, 0, 0, 0, 1, 0x65, 0, 1, 0];
        assert_eq!(
            units(&packet, Framing::StartCodes),
            Ok(vec![&[0x67, 5][..], &[0x68], &[0x65, 0, 1]])
        );
        assert_eq!(units(&[1, 2, 3], Framing::StartCodes), Ok(vec![]));
    }

    #[test]
    fn splits_with_sizes() {
        assert_eq!(
            units(&[0, 2, 7, 8, 0, 1, 9], Framing::Sizes(2)),
            Ok(vec![&[7, 8][..], &[9]])
        );
        assert!(units(&[0, 3, 7, 8], Framing::Sizes(2)).is_err());
        assert!(units(&[0], Framing::Sizes(2)).is_err());
    }

    #[test]
    fn reads_a_configuration() {
        let data = [1, 66, 0, 30, 0xff, 0xe1, 0, 2, 0x67, 1, 1, 0, 1, 0x68];
        let configuration = Configuration::parse(&data).expect("the configuration is valid");
        assert_eq!(configuration.framing, Framing::Sizes(4));
        assert_eq!(configuration.units, [&[0x67, 1][..], &[0x68]]);
        for len in 0..data.len() {
            assert!(Configuration::parse(&data[..len]).is_err());
        }
    }
}
