//! Symbols of the blocks, and their codes in the file.

use crate::encoder::huffman::Codes;
use crate::encoder::transform::Block;
use crate::error::OutOfMemory;
use crate::tables::NATURAL_ORDER;

/// Number of symbols that a table can have.
pub(super) const TABLE_LEN: usize = 256;

/// Largest number of symbols of a block.
const BLOCK_LEN: usize = 64;

/// Symbol for 16 zeros.
const ZEROS: u32 = 0xf0;
/// Symbol for zeros until the end of the block.
const END: u32 = 0;

/// For each group of four coefficients of a block, and for each set of them, the bits of their positions in the file.
const POSITIONS: [[u64; 16]; 16] = {
    let mut positions = [[0; 16]; 16];
    let mut position = 0;
    while position < 64 {
        let index = NATURAL_ORDER[position] as usize;
        let mut set = 0;
        while set < 16 {
            if set >> (index % 4) & 1 != 0 {
                positions[index / 4][set] |= 1 << position;
            }
            set += 1;
        }
        position += 1;
    }
    positions
};

/// Symbols of some blocks, with the numbers that follow them.
///
/// The lowest byte of each is the symbol, and the two bits after it are its table: those of the first coefficients for
/// the brightness and the colors, then those of the other coefficients. The high half is the number.
pub(super) struct Symbols {
    values: Vec<u32>,
    len: usize,
    counts: [u64; 4 * TABLE_LEN],
}

impl Symbols {
    pub(super) fn new(block_count: usize) -> Result<Self, OutOfMemory> {
        Ok(Self {
            values: crate::memory::zeros(block_count * BLOCK_LEN)?,
            len: 0,
            counts: [0; 4 * TABLE_LEN],
        })
    }

    /// Number of times that each symbol of each table was used, even before [`clear`](Self::clear).
    pub(super) fn counts(&self) -> &[u64; 4 * TABLE_LEN] {
        &self.counts
    }

    pub(super) fn values(&self) -> &[u32] {
        &self.values[..self.len]
    }

    pub(super) fn clear(&mut self) {
        self.len = 0;
    }

    /// Adds a block. `used` has a bit for each coefficient, and `table` is 0 for the brightness or 1 for the colors.
    #[inline(always)]
    pub(super) fn push(&mut self, block: &Block, used: u64, table: u32, last_first: &mut i16) {
        let Some(values) = self.values[self.len..].get_mut(..BLOCK_LEN) else {
            return;
        };
        let mut len = 0;
        let mut push = |symbol: u32, number: u32| {
            values[len % BLOCK_LEN] = symbol | number << 16;
            self.counts[symbol as usize % (4 * TABLE_LEN)] += 1;
            len += 1;
        };

        let (size, number) = split(i32::from(block[0]) - i32::from(*last_first));
        *last_first = block[0];
        push(table << 8 | size, number);

        let table = (2 + table) << 8;
        let mut positions = 0;
        let mut rest = used & !1;
        for groups in POSITIONS.chunks_exact(4) {
            if rest == 0 {
                break;
            }
            for (i, group) in groups.iter().enumerate() {
                positions |= group[(rest >> (4 * i)) as usize % 16];
            }
            rest >>= 16;
        }
        let mut next = 1;
        while positions != 0 {
            let position = positions.trailing_zeros();
            positions &= positions - 1;
            let mut zeros = position - next;
            while zeros >= 16 {
                push(table | ZEROS, 0);
                zeros -= 16;
            }
            let (size, number) = split(block[usize::from(NATURAL_ORDER[position as usize]) % 64].into());
            push(table | zeros << 4 | size, number);
            next = position + 1;
        }
        if next < 64 {
            push(table | END, 0);
        }
        self.len += len;
    }

    /// Adds a block that is outside the picture, and that repeats the average of the previous one.
    pub(super) fn push_empty(&mut self, table: u32, last_first: &mut i16) {
        let mut block = [0; 64];
        block[0] = *last_first;
        self.push(&block, 0, table, last_first);
    }
}

/// Returns the number of bits of a value, and these bits: those of the value, or their opposites if it is negative.
#[inline(always)]
fn split(value: i32) -> (u32, u32) {
    let sign = value >> 31;
    let positive = ((value ^ sign) - sign) as u32;
    // The lowest bit is for zero, which has no logarithm.
    let size = (positive << 1 | 1).ilog2();
    (size, (value + sign) as u32 & ((1 << size) - 1))
}

/// Writes the codes of the symbols.
pub(super) struct BitWriter {
    out: Vec<u8>,
    /// The next bits are the lowest ones.
    bits: u64,
    /// Number of bits, at most 7 between the calls.
    len: u32,
}

impl BitWriter {
    /// `out` is the start of the file.
    pub(super) fn new(out: Vec<u8>) -> Self {
        Self { out, bits: 0, len: 0 }
    }

    pub(super) fn write(&mut self, symbols: &[u32], codes: &Codes) -> Result<(), OutOfMemory> {
        /// Number of symbols that are written at once.
        const GROUP: usize = 256;
        /// Two symbols and what is before them give at most 7 bytes, each of which can have a zero after it.
        const ROOM: usize = GROUP / 2 * 14 + 8;

        let mut bytes = [0; ROOM];
        for group in symbols.chunks(GROUP) {
            let (mut bits, mut len) = (self.bits, self.len);
            let mut end = 0;
            for pair in group.chunks(2) {
                for &symbol in pair {
                    let code = codes.0[symbol as usize % (4 * TABLE_LEN)];
                    bits = bits << (code & 31) | u64::from(code >> 5 | symbol >> 16);
                    len += code & 31;
                }
                end = store(&mut bytes, end, bits, len);
                len %= 8;
            }
            (self.bits, self.len) = (bits, len);
            self.out.try_reserve(end).map_err(|_| OutOfMemory)?;
            self.out.extend_from_slice(&bytes[..end]);
        }
        Ok(())
    }

    /// Fills the last byte with ones, and returns the file.
    pub(super) fn finish(mut self) -> Vec<u8> {
        if self.len != 0 {
            let missing = 8 - self.len;
            let mut bytes = [0; 8];
            let end = store(&mut bytes, 0, self.bits << missing | ((1 << missing) - 1), 8);
            self.out.extend_from_slice(&bytes[..end]);
        }
        self.out
    }
}

/// Writes the whole bytes of `len` bits, and returns the end of these bytes. A zero comes after each `0xff`.
#[inline(always)]
fn store(bytes: &mut [u8], mut start: usize, bits: u64, len: u32) -> usize {
    const LOW: u64 = u64::MAX / 0xff;

    let value = bits << (64 - len);
    let count = (len / 8) as usize;
    let has_ones = (!value).wrapping_sub(LOW) & value & (LOW << 7) != 0;
    if !has_ones {
        if let Some(bytes) = bytes.get_mut(start..start + 8) {
            bytes.copy_from_slice(&value.to_be_bytes());
        }
        return start + count;
    }
    for byte in value.to_be_bytes().into_iter().take(count) {
        bytes[start] = byte;
        start += 1;
        if byte == 0xff {
            bytes[start] = 0;
            start += 1;
        }
    }
    start
}
