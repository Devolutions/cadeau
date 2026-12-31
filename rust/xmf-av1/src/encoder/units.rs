//! Writes the units of a packet ("OBU"): sections 5.3 and 5.11.1 of the specification.

use super::memory::{reserve, OutOfMemory};
use crate::bits::{write_leb128, BitWriter};
use crate::header::TileInfo;

/// Units that the encoder writes, with their numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum UnitKind {
    SequenceHeader = 1,
    TemporalDelimiter = 2,
    /// A header, and all the tiles.
    Frame = 6,
}

/// Adds a unit to a packet, with its size.
pub fn write_unit(kind: UnitKind, payload: &[u8], packet: &mut Vec<u8>) {
    start_unit(kind, payload.len(), packet);
    packet.extend_from_slice(payload);
}

fn start_unit(kind: UnitKind, size: usize, packet: &mut Vec<u8>) {
    const HAS_SIZE: u8 = 0b10;

    packet.push((kind as u8) << 3 | HAS_SIZE);
    write_leb128(size as u32, packet);
}

/// Sets how many bytes the sizes of the tiles take. The header of the frame has this number.
pub fn set_size_bytes(info: &mut TileInfo, tiles: &[&[u8]]) {
    // The last tile has no size.
    let sized = tiles.split_last().map_or(tiles, |(_, sized)| sized);
    let longest = sized.iter().map(|tile| tile.len() - 1).max().unwrap_or(0) as u32;
    info.size_bytes = (u32::BITS - longest.leading_zeros()).div_ceil(8).max(1) as usize;
}

/// Adds a frame to a packet: its header, then its tiles.
pub fn write_frame(
    header: BitWriter,
    info: &TileInfo,
    tiles: &[&[u8]],
    packet: &mut Vec<u8>,
) -> Result<(), OutOfMemory> {
    /// More than what the start of a unit takes.
    const UNIT_START: usize = 16;

    debug_assert_eq!(info.count(), tiles.len());
    let header = header.finish();
    let has_flag = tiles.len() > 1; // tile_start_and_end_present_flag
    let sizes = tiles.len().saturating_sub(1) * info.size_bytes;
    let size = header.len() + usize::from(has_flag) + sizes + tiles.iter().map(|tile| tile.len()).sum::<usize>();
    reserve(packet, UNIT_START + size)?;
    start_unit(UnitKind::Frame, size, packet);
    packet.extend_from_slice(&header);
    if has_flag {
        packet.push(0);
    }
    for (index, tile) in tiles.iter().enumerate() {
        if index + 1 < tiles.len() {
            packet.extend_from_slice(&(tile.len() as u32 - 1).to_le_bytes()[..info.size_bytes]);
        }
        packet.extend_from_slice(tile);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::FrameSize;

    const SIZE: FrameSize = FrameSize {
        width: 128,
        height: 64,
        upscaled_width: 128,
        superres_denominator: 8,
        render_width: 128,
        render_height: 64,
    };

    /// Sizes of tiles where one more byte is needed for the size, or not yet.
    #[test]
    fn sizes_of_tiles_take_as_few_bytes_as_possible() {
        const LAST: usize = 100_000;

        let mut info = TileInfo::uniform(SIZE, false, 1, 0);
        for (length, bytes) in [(1, 1), (256, 1), (257, 2), (65536, 2), (65537, 3)] {
            // The size of the last tile does not count.
            let tiles = [&vec![7; length][..], &[9; LAST]];
            set_size_bytes(&mut info, &tiles);
            assert_eq!(info.size_bytes, bytes, "{length}");

            let mut packet = Vec::new();
            let mut header = BitWriter::new();
            header.bits(0xA5, 8);
            write_frame(header, &info, &tiles, &mut packet).unwrap();

            assert_eq!(packet[0], 6 << 3 | 2);
            let (_, size_length) = crate::bits::read_leb128(&packet[1..]).unwrap();
            let payload = &packet[1 + size_length..];
            assert_eq!(payload.len(), 1 + 1 + bytes + length + LAST);
            let size = (0..bytes).map(|index| usize::from(payload[2 + index]) << (8 * index));
            assert_eq!(size.sum::<usize>(), length - 1);
            assert_eq!(payload[2 + bytes + length - 1..][..2], [7, 9]);
        }
    }
}
