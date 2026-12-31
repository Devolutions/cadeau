//! The three headers of a stream.

use crate::bits::{bit_width, BitReader};
use crate::codebook::{Budget, Codebook};
use crate::floor0::Floor0;
use crate::floor1::Floor1;
use crate::residue::Residue;
use crate::{HeaderError, MAX_CHANNELS};

/// All that is needed to decode the packets.
#[derive(Clone, Debug)]
pub(crate) struct Setup {
    pub(crate) channels: usize,
    pub(crate) sample_rate: u32,
    /// Lengths of short and long blocks.
    pub(crate) blocks: [usize; 2],
    pub(crate) books: Vec<Codebook>,
    pub(crate) floors: Vec<Floor>,
    pub(crate) residues: Vec<Residue>,
    pub(crate) mappings: Vec<Mapping>,
    pub(crate) modes: Vec<Mode>,
}

#[derive(Clone, Debug)]
pub(crate) enum Floor {
    Zero(Floor0),
    One(Box<Floor1>),
}

#[derive(Clone, Debug)]
pub(crate) struct Mapping {
    pub(crate) couplings: Vec<Coupling>,
    /// For each channel, the index of its floor.
    pub(crate) floors: Vec<usize>,
    pub(crate) submaps: Vec<Submap>,
}

/// Two channels that were changed to one with the louder of both and one with the difference.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Coupling {
    pub(crate) magnitude: usize,
    pub(crate) angle: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Submap {
    pub(crate) channels: Vec<usize>,
    pub(crate) residue: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Mode {
    pub(crate) is_long: bool,
    pub(crate) mapping: usize,
}

impl Setup {
    /// Reads the private data of a WebM track: the number of packets less one, the lengths of all of them but the last, then the
    /// packets.
    pub(crate) fn parse(private_data: &[u8]) -> Result<Self, HeaderError> {
        let [identification, setup] = split_headers(private_data).ok_or(HeaderError::Invalid)?;
        let mut reader = open_header(identification, 1).ok_or(HeaderError::Invalid)?;
        let mut read = |bits| reader.read(bits).ok_or(HeaderError::Invalid);
        let version = read(32)?;
        let channels = read(8)? as usize;
        let sample_rate = read(32)?;
        for _ in 0..3 {
            read(32)?; // The bit rates, which are only a hint.
        }
        let short_bits = read(4)?;
        let long_bits = read(4)?;
        let is_valid = version == 0 && channels > 0 && sample_rate > 0 && 6 <= short_bits && short_bits <= long_bits;
        if !is_valid || long_bits > 13 || read(1)? == 0 {
            return Err(HeaderError::Invalid);
        }
        if channels > MAX_CHANNELS {
            return Err(HeaderError::TooManyChannels);
        }
        let blocks = [1 << short_bits, 1 << long_bits];

        let mut reader = open_header(setup, 5).ok_or(HeaderError::Invalid)?;
        let reader = &mut reader;
        let mut budget = Budget::new();
        let books: Vec<Codebook> = parse_list(reader, 8, |reader| Codebook::parse(reader, &mut budget))?;
        // An old part that is not used.
        parse_list(reader, 6, |reader| match reader.read(16) {
            Some(0) => Ok(()),
            _ => Err(HeaderError::Invalid),
        })?;
        let floors = parse_list(reader, 6, |reader| match reader.read(16) {
            Some(0) => Floor0::parse(reader, &books, blocks.map(|len| len / 2)).map(Floor::Zero),
            Some(1) => Floor1::parse(reader, books.len()).map(|floor| Floor::One(Box::new(floor))),
            _ => Err(HeaderError::Invalid),
        })?;
        let residues = parse_list(reader, 6, |reader| Residue::parse(reader, &books))?;
        let mappings = parse_list(reader, 6, |reader| {
            Mapping::parse(reader, channels, floors.len(), residues.len()).ok_or(HeaderError::Invalid)
        })?;
        let modes = parse_list(reader, 6, |reader| {
            Mode::parse(reader, mappings.len()).ok_or(HeaderError::Invalid)
        })?;
        if reader.read(1) != Some(1) {
            return Err(HeaderError::Invalid);
        }
        Ok(Self {
            channels,
            sample_rate,
            blocks,
            books,
            floors,
            residues,
            mappings,
            modes,
        })
    }
}

/// Returns the first packet and the last one. The one between them has comments.
fn split_headers(data: &[u8]) -> Option<[&[u8]; 2]> {
    let (&last_index, mut rest) = data.split_first()?;
    if last_index != 2 {
        return None;
    }
    let mut lengths = [0; 2];
    for length in &mut lengths {
        loop {
            let (&byte, after) = rest.split_first()?;
            rest = after;
            *length += usize::from(byte);
            if byte < 255 {
                break;
            }
        }
    }
    let setup = rest.get(lengths[0] + lengths[1]..)?;
    Some([&rest[..lengths[0]], setup])
}

/// Checks the start of a header.
fn open_header(packet: &[u8], kind: u8) -> Option<BitReader<'_>> {
    let rest = packet.strip_prefix(&[kind])?.strip_prefix(b"vorbis")?;
    Some(BitReader::new(rest))
}

/// Reads a number of items, then the items.
fn parse_list<T>(
    reader: &mut BitReader<'_>,
    count_bits: u32,
    mut parse: impl FnMut(&mut BitReader<'_>) -> Result<T, HeaderError>,
) -> Result<Vec<T>, HeaderError> {
    let last = reader.read(count_bits).ok_or(HeaderError::Invalid)?;
    (0..=last).map(|_| parse(reader)).collect()
}

impl Mapping {
    fn parse(reader: &mut BitReader<'_>, channels: usize, floor_count: usize, residue_count: usize) -> Option<Self> {
        if reader.read(16)? != 0 {
            return None;
        }
        let submap_count = if reader.read_flag()? {
            reader.read_usize(4)? + 1
        } else {
            1
        };
        let coupling_count = if reader.read_flag()? { reader.read(8)? + 1 } else { 0 };
        let channel_bits = bit_width(channels as u32 - 1);
        let read_coupling = |_| {
            let coupling = Coupling {
                magnitude: reader.read_usize(channel_bits)?,
                angle: reader.read_usize(channel_bits)?,
            };
            let is_valid = coupling.magnitude.max(coupling.angle) < channels && coupling.magnitude != coupling.angle;
            is_valid.then_some(coupling)
        };
        let couplings = (0..coupling_count).map(read_coupling).collect::<Option<_>>()?;
        if reader.read(2)? != 0 {
            return None;
        }
        let mut submap_of = vec![0; channels];
        if submap_count > 1 {
            for submap in &mut submap_of {
                *submap = reader.read_usize(4).filter(|&submap| submap < submap_count)?;
            }
        }
        let mut submaps = Vec::with_capacity(submap_count);
        let mut floors = vec![0; channels];
        for i in 0..submap_count {
            reader.read(8)?; // Not used.
            let floor = reader.read_usize(8).filter(|&floor| floor < floor_count)?;
            let residue = reader.read_usize(8).filter(|&residue| residue < residue_count)?;
            let channels: Vec<usize> = (0..channels).filter(|&channel| submap_of[channel] == i).collect();
            for &channel in &channels {
                floors[channel] = floor;
            }
            submaps.push(Submap { channels, residue });
        }
        Some(Self {
            couplings,
            floors,
            submaps,
        })
    }
}

impl Mode {
    fn parse(reader: &mut BitReader<'_>, mapping_count: usize) -> Option<Self> {
        let is_long = reader.read_flag()?;
        let (window, transform) = (reader.read(16)?, reader.read(16)?);
        let mapping = reader.read_usize(8)?;
        (window == 0 && transform == 0 && mapping < mapping_count).then_some(Self { is_long, mapping })
    }
}
