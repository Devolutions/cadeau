//! Coefficients of the blocks, from the bits of the scans.

use crate::decoder::bit_reader::BitReader;
use crate::decoder::huffman::DecodingTable;
use crate::decoder::markers::{next_marker, Scan};
use crate::error::{DecodeError, Result};
use crate::tables::NATURAL_ORDER;

/// Coefficients of 8x8 pixels, in the order of the pixels.
pub(super) type Block = [i16; 64];

/// What a scan has of the coefficients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Coding {
    Sequential,
    /// The first bits of the first coefficients, down to this one.
    DcFirst(u8),
    /// This bit of the first coefficients.
    DcRefine(u8),
    AcFirst(AcScan),
    AcRefine(AcScan),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AcScan {
    /// The coefficients in the scan, in the order of the file.
    pub(super) first: u8,
    pub(super) last: u8,
    /// Position of the lowest bit in the scan.
    pub(super) shift: u8,
}

impl Coding {
    pub(super) fn progressive(first: u8, last: u8, previous_shift: u8, shift: u8) -> Result<Self> {
        const INVALID: DecodeError = DecodeError::Corrupt("invalid progressive scan");

        let is_first = previous_shift == 0;
        if shift > 13 || !is_first && previous_shift != shift + 1 {
            return Err(INVALID);
        }
        let ac = AcScan { first, last, shift };
        match (first, last) {
            (0, 0) if is_first => Ok(Self::DcFirst(shift)),
            (0, 0) => Ok(Self::DcRefine(shift)),
            (1..=63, 1..=63) if first <= last => Ok(if is_first {
                Self::AcFirst(ac)
            } else {
                Self::AcRefine(ac)
            }),
            _ => Err(INVALID),
        }
    }

    pub(super) fn is_ac_only(self) -> bool {
        matches!(self, Self::AcFirst(_) | Self::AcRefine(_))
    }

    pub(super) fn has_dc_codes(self) -> bool {
        matches!(self, Self::Sequential | Self::DcFirst(_))
    }

    pub(super) fn has_ac_codes(self) -> bool {
        matches!(self, Self::Sequential) || self.is_ac_only()
    }
}

#[derive(Debug, Clone)]
pub(super) struct ScanComponent {
    /// Index in the components of the picture.
    pub(super) index: usize,
    /// Number of blocks in a unit of the scan.
    pub(super) h: usize,
    pub(super) v: usize,
    pub(super) dc_table: Option<Box<DecodingTable>>,
    pub(super) ac_table: Option<Box<DecodingTable>>,
}

impl ScanComponent {
    /// The tables of a component of a sequential scan.
    pub(super) fn tables(&self) -> Result<(&DecodingTable, &DecodingTable)> {
        match (&self.dc_table, &self.ac_table) {
            (Some(dc), Some(ac)) => Ok((dc, ac)),
            _ => Err(DecodeError::Corrupt("missing table")),
        }
    }
}

/// Reads the blocks of a scan.
#[derive(Debug)]
pub(super) struct ScanReader<'a> {
    pub(super) bits: BitReader<'a>,
    /// The last first coefficient of each component.
    pub(super) predictions: [i16; 4],
    /// Number of blocks without anything else in the scan.
    end_run: u32,
    restart_interval: u32,
    /// Number of units before the next restart marker.
    units_left: u32,
    next_restart: u8,
}

impl<'a> ScanReader<'a> {
    pub(super) fn new(data: &'a [u8], scan: &Scan) -> Self {
        Self {
            bits: BitReader::new(data),
            predictions: [0; 4],
            end_run: 0,
            restart_interval: scan.restart_interval,
            units_left: match scan.restart_interval {
                0 => u32::MAX,
                interval => interval,
            },
            next_restart: 0,
        }
    }

    /// Must be called before each unit.
    #[inline(always)]
    pub(super) fn start_unit(&mut self) -> Result<()> {
        if self.units_left == 0 {
            self.restart()?;
        }
        self.units_left -= 1;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn restart(&mut self) -> Result<()> {
        self.units_left = u32::MAX;
        if self.restart_interval == 0 {
            return Ok(());
        }
        self.check()?;
        let (marker, data) = next_marker(self.bits.rest())?;
        if marker != 0xd0 + self.next_restart {
            return Err(DecodeError::Corrupt("missing restart marker"));
        }
        self.bits = BitReader::new(data);
        self.predictions = [0; 4];
        self.end_run = 0;
        self.units_left = self.restart_interval;
        self.next_restart = (self.next_restart + 1) & 7;
        Ok(())
    }

    /// Returns an error if what was read is not valid. Must be called from time to time, and at the end.
    pub(super) fn check(&self) -> Result<()> {
        // What is read after the end is not valid either.
        if self.bits.is_past_end() {
            // Something else may follow the bits.
            return Err(match next_marker(self.bits.rest()) {
                Ok(_) => DecodeError::Corrupt("missing coefficients"),
                Err(error) => error,
            });
        }
        if self.bits.is_corrupt() {
            return Err(DecodeError::Corrupt("invalid coefficients"));
        }
        Ok(())
    }

    /// Reads the first bits of the first coefficient of a block.
    #[inline(always)]
    pub(super) fn read_dc_first(&mut self, component: usize, table: &DecodingTable, shift: u8, block: &mut Block) {
        self.bits.refill();
        let (_, difference) = table.read_with_value(&mut self.bits);
        let prediction = &mut self.predictions[component];
        *prediction = prediction.wrapping_add(difference);
        block[0] = *prediction << shift;
    }

    /// Reads the other coefficients of a block of a sequential scan, and returns the position of the last one.
    #[inline(always)]
    pub(super) fn read_ac_sequential(&mut self, table: &DecodingTable, block: &mut Block) -> usize {
        read_ac(&mut self.bits, table, block)
    }

    #[inline(always)]
    pub(super) fn read_dc_refine(&mut self, shift: u8, block: &mut Block) {
        if self.bits.read_bit() {
            block[0] |= 1 << shift;
        }
    }

    /// Reads the number of blocks that end now, after a symbol that says how many bits it has.
    #[inline(always)]
    fn read_end_run(&mut self, len: usize) -> u32 {
        (1 << len) + self.bits.read(len as u32)
    }

    /// `used` has a bit for each coefficient that is not zero, in the order of the file.
    #[inline(always)]
    pub(super) fn read_ac_first(&mut self, table: &DecodingTable, scan: AcScan, block: &mut Block, used: &mut u64) {
        if self.end_run > 0 {
            self.end_run -= 1;
            return;
        }
        let last = usize::from(scan.last);
        let mut position = usize::from(scan.first);
        while position <= last {
            self.bits.refill();
            let (entry, value) = table.read_with_value(&mut self.bits);
            if entry.size() == 0 && entry.run() < 15 {
                self.end_run = self.read_end_run(entry.run()) - 1;
                return;
            }
            position += entry.run();
            if entry.size() != 0 {
                let value = value << scan.shift;
                block[usize::from(NATURAL_ORDER[position])] = value;
                *used |= u64::from(value != 0) << (position & 63);
            }
            position += 1;
        }
        if position > last + 1 {
            self.bits.set_corrupt();
        }
    }

    #[inline(always)]
    pub(super) fn read_ac_refine(&mut self, table: &DecodingTable, scan: AcScan, block: &mut Block, used: &mut u64) {
        let last = u32::from(scan.last);
        // The coefficients that are not done yet.
        let mut left = u64::MAX << scan.first & u64::MAX >> (63 - last);
        let bit = 1i16 << scan.shift;
        while self.end_run == 0 && left != 0 {
            self.bits.refill();
            let (entry, value) = table.read_with_value(&mut self.bits);
            if entry.size() == 0 && entry.run() < 15 {
                self.end_run = self.read_end_run(entry.run());
                break;
            }
            if entry.size() > 1 {
                self.bits.set_corrupt();
            }
            // Skips the zeros, and refines the other coefficients.
            let mut zeros = left & !*used;
            for _ in 0..entry.run() {
                zeros &= zeros.wrapping_sub(1);
            }
            if zeros == 0 {
                self.refine(left & *used, bit, block);
                if entry.size() != 0 {
                    self.bits.set_corrupt();
                }
                return;
            }
            let position = zeros.trailing_zeros();
            let after = u64::MAX << position << 1;
            self.refine(left & *used & !after, bit, block);
            left &= after;
            if entry.size() != 0 {
                block[usize::from(NATURAL_ORDER[position as usize])] = value.signum() << scan.shift;
                *used |= 1 << position;
            }
        }
        if self.end_run > 0 {
            self.refine(left & *used, bit, block);
            self.end_run -= 1;
        }
    }

    /// Reads one more bit of some coefficients.
    #[inline(always)]
    fn refine(&mut self, mut positions: u64, bit: i16, block: &mut Block) {
        while positions != 0 {
            let position = positions.trailing_zeros() as usize;
            positions &= positions - 1;
            let coefficient = &mut block[usize::from(NATURAL_ORDER[position])];
            // Only a damaged file already has the bit.
            let is_new = self.bits.read_bit() & (*coefficient & bit == 0);
            let sign = *coefficient >> 15 | 1;
            *coefficient = coefficient.wrapping_add(sign * bit * i16::from(is_new));
        }
    }
}

/// Reads a block of a sequential scan. Its coefficients must be zeros.
///
/// Returns the difference of the first coefficient with the one of the last block, and the position of the last
/// coefficient that is not zero, in the order of the file.
#[inline(always)]
pub(super) fn read_block(
    bits: &mut BitReader<'_>,
    (dc_table, ac_table): (&DecodingTable, &DecodingTable),
    block: &mut Block,
) -> (i16, usize) {
    bits.refill();
    let (_, difference) = dc_table.read_with_value(bits);
    (difference, read_ac(bits, ac_table, block))
}

/// Reads the coefficients after the first one, and returns the position of the last one that is not zero.
#[inline(always)]
fn read_ac(bits: &mut BitReader<'_>, table: &DecodingTable, block: &mut Block) -> usize {
    let mut position = 0;
    loop {
        bits.refill();
        let (entry, value) = table.read_with_value(bits);
        if entry.size() == 0 {
            if entry.run() < 15 {
                return position;
            }
            if position + 16 >= 63 {
                if position + 16 > 63 {
                    bits.set_corrupt();
                }
                return position;
            }
            position += 16;
            continue;
        }
        position += entry.run() + 1;
        block[usize::from(NATURAL_ORDER[position])] = value;
        if position >= 63 {
            if position > 63 {
                bits.set_corrupt();
            }
            return 63;
        }
    }
}
