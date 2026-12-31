//! Units of a stream ("OBU"): sections 5.3 and 5.11.1 of the specification.

use crate::bits::{read_leb128, BitReader};
use crate::error::{DecodeError, Result};
use crate::header::TileInfo;
use crate::memory::reserve;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    SequenceHeader,
    TemporalDelimiter,
    FrameHeader,
    TileGroup,
    Metadata,
    /// A header and its first tiles.
    Frame,
    RedundantFrameHeader,
    TileList,
    Padding,
    /// A decoder has to ignore it.
    Reserved,
}

/// A unit of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit<'data> {
    pub kind: UnitKind,
    /// Temporal and spatial layers, when the unit has them.
    pub layers: Option<(u8, u8)>,
    pub payload: &'data [u8],
}

/// Reads the units of a packet, one after the other.
#[derive(Debug, Clone)]
pub struct Units<'data> {
    rest: &'data [u8],
}

impl<'data> Units<'data> {
    pub fn new(packet: &'data [u8]) -> Self {
        Self { rest: packet }
    }

    fn read(&mut self) -> Result<Unit<'data>> {
        const CUT: DecodeError = DecodeError::Corrupt("a unit is cut");

        let mut r = BitReader::new(self.rest);
        if r.flag()? {
            return Err(DecodeError::Corrupt("a unit has a wrong header"));
        }
        let kind = match r.byte(4)? {
            1 => UnitKind::SequenceHeader,
            2 => UnitKind::TemporalDelimiter,
            3 => UnitKind::FrameHeader,
            4 => UnitKind::TileGroup,
            5 => UnitKind::Metadata,
            6 => UnitKind::Frame,
            7 => UnitKind::RedundantFrameHeader,
            8 => UnitKind::TileList,
            15 => UnitKind::Padding,
            _ => UnitKind::Reserved,
        };
        let has_extension = r.flag()?;
        let has_size = r.flag()?;
        r.flag()?;
        let mut layers = None;
        if has_extension {
            layers = Some((r.byte(3)?, r.byte(2)?));
            r.bits(3)?;
        }
        let rest = self.rest.get(r.align()..).ok_or(CUT)?;
        // Without a size, the unit is the last one.
        let (size, size_len) = if has_size {
            read_leb128(rest)?
        } else {
            (rest.len() as u32, 0)
        };
        let rest = &rest[size_len..];
        if size as usize > rest.len() {
            return Err(CUT);
        }
        let (payload, rest) = rest.split_at(size as usize);
        self.rest = rest;
        Ok(Unit { kind, layers, payload })
    }
}

impl<'data> Iterator for Units<'data> {
    type Item = Result<Unit<'data>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let unit = self.read();
        if unit.is_err() {
            self.rest = &[];
        }
        Some(unit)
    }
}

/// Adds the data of each tile of `tile_group_obu()` to `tiles`, which has the ones before.
pub fn read_tile_group<'data>(mut data: &'data [u8], info: &TileInfo, tiles: &mut Vec<&'data [u8]>) -> Result<()> {
    const CUT: DecodeError = DecodeError::Corrupt("a tile is cut");

    let count = info.count();
    let mut range = (0, count - 1);
    if count > 1 {
        let mut r = BitReader::new(data);
        let has_range = r.flag()?;
        if has_range {
            let bits = info.columns_log2 + info.rows_log2;
            range = (r.bits(bits)? as usize, r.bits(bits)? as usize);
        }
        data = &data[r.align()..];
    }
    if range.0 != tiles.len() || range.1 < range.0 || range.1 >= count {
        return Err(DecodeError::Corrupt("the tiles are not in order"));
    }
    reserve(tiles, range.1 + 1 - range.0)?;
    for _ in range.0..range.1 {
        if data.len() < info.size_bytes {
            return Err(CUT);
        }
        let (size, rest) = data.split_at(info.size_bytes);
        let size = size.iter().rev().fold(0, |size, byte| size << 8 | usize::from(*byte)) + 1;
        if size > rest.len() {
            return Err(CUT);
        }
        let (tile, rest) = rest.split_at(size);
        tiles.push(tile);
        data = rest;
    }
    if data.is_empty() {
        return Err(CUT);
    }
    tiles.push(data);
    Ok(())
}
