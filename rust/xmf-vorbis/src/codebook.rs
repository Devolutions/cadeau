//! Codebooks: Huffman codes, each with a number or a vector.

use crate::bits::{bit_width, BitReader};
use crate::HeaderError;

/// Bits of the codes that are found with one access to a table.
const MAX_TABLE_BITS: u32 = 10;

/// What all the codebooks of a stream may use together. The encoders use far less. Without a limit, a header of a few bytes
/// could ask for gigabytes.
#[derive(Debug)]
pub(crate) struct Budget {
    /// Codes, used or not.
    entries: usize,
    /// Numbers of the vectors.
    values: usize,
}

impl Budget {
    pub(crate) fn new() -> Self {
        Self {
            entries: 1 << 20,
            values: 1 << 22,
        }
    }

    fn take(from: &mut usize, count: usize) -> Result<(), HeaderError> {
        *from = from.checked_sub(count).ok_or(HeaderError::TooLarge)?;
        Ok(())
    }
}

/// The codes are sorted, as numbers whose highest bit is the first bit of the code. Their place in this order is a "rank".
#[derive(Clone, Debug, Default)]
pub(crate) struct Codebook {
    dimensions: usize,
    /// Number of entries, with those that have no code.
    entry_count: usize,
    has_vectors: bool,
    /// For each rank, the code in the highest bits.
    codes: Vec<u32>,
    /// For each rank, the length of the code.
    lengths: Vec<u8>,
    /// For each rank, the entry.
    entries: Vec<u32>,
    /// For each rank, `dimensions` values.
    values: Vec<f32>,
    /// For each value of the next `table_bits` bits, the length and the rank of the code. The length is 0 for longer codes, with
    /// a place in `ranges` instead of the rank.
    table: Vec<u32>,
    table_bits: u32,
    /// The first rank and the end of the ranks of the codes that start with the same bits.
    ranges: Vec<(u32, u32)>,
}

const LENGTH_BITS: u32 = 8;

impl Codebook {
    pub(crate) fn parse(reader: &mut BitReader<'_>, budget: &mut Budget) -> Result<Self, HeaderError> {
        const SYNC: u32 = 0x56_4342;

        if reader.read(24) != Some(SYNC) {
            return Err(HeaderError::Invalid);
        }
        let dimensions = reader.read_usize(16).ok_or(HeaderError::Invalid)?;
        let entry_count = reader.read_usize(24).ok_or(HeaderError::Invalid)?;
        if bit_width(dimensions as u32) + bit_width(entry_count as u32) > 24 {
            return Err(HeaderError::Invalid); // As in libvorbis.
        }
        Budget::take(&mut budget.entries, entry_count)?;
        let lengths = parse_lengths(reader, entry_count).ok_or(HeaderError::Invalid)?;
        let used = lengths.iter().filter(|&&length| length > 0).count();

        let lookup = Lookup::parse(reader, dimensions, entry_count).ok_or(HeaderError::Invalid)?;
        let codes = assign_codes(&lengths).ok_or(HeaderError::Invalid)?;
        let mut order: Vec<(u32, u32)> = codes.into_iter().zip(0..).collect();
        order.sort_unstable();
        // The numbers are first those of the used entries.
        let used_entries: Vec<u32> = (0..)
            .zip(&lengths)
            .filter(|(_, &length)| length > 0)
            .map(|(i, _)| i)
            .collect();
        for (_, index) in &mut order {
            *index = used_entries[*index as usize];
        }

        let mut book = Self {
            dimensions,
            entry_count,
            has_vectors: lookup.is_some(),
            codes: order.iter().map(|&(code, _)| code).collect(),
            lengths: order.iter().map(|&(_, entry)| lengths[entry as usize]).collect(),
            entries: order.iter().map(|&(_, entry)| entry).collect(),
            ..Self::default()
        };
        if let Some(lookup) = lookup {
            Budget::take(&mut budget.values, used * dimensions)?;
            book.values.reserve_exact(used * dimensions);
            for &entry in &book.entries {
                lookup.push_vector(entry as usize, dimensions, &mut book.values);
            }
        }
        book.make_table();
        Ok(book)
    }

    fn make_table(&mut self) {
        let Some(&longest) = self.lengths.iter().max() else {
            return;
        };
        self.table_bits = u32::from(longest).min(MAX_TABLE_BITS);
        self.table = vec![0; 1 << self.table_bits];
        if self.codes.len() == 1 {
            // A code of one bit, whose value does not matter.
            self.table.fill(1);
            return;
        }

        let mut rank = 0;
        while rank < self.codes.len() {
            let (code, length) = (self.codes[rank], u32::from(self.lengths[rank]));
            let start = code.reverse_bits() as usize;
            if length <= self.table_bits {
                for entry in self.table[start..].iter_mut().step_by(1 << length) {
                    *entry = (rank as u32) << LENGTH_BITS | length;
                }
                rank += 1;
            } else {
                let shift = u32::BITS - self.table_bits;
                let prefix = code >> shift;
                let count = self.codes[rank..].partition_point(|code| code >> shift == prefix);
                self.table[start & ((1 << self.table_bits) - 1)] = (self.ranges.len() as u32) << LENGTH_BITS;
                self.ranges.push((rank as u32, (rank + count) as u32));
                rank += count;
            }
        }
    }

    pub(crate) fn dimensions(&self) -> usize {
        self.dimensions
    }

    pub(crate) fn entry_count(&self) -> usize {
        self.entry_count
    }

    pub(crate) fn has_vectors(&self) -> bool {
        self.has_vectors
    }

    /// Whether no entry has a code. Such a codebook is valid, but cannot be read.
    pub(crate) fn is_empty(&self) -> bool {
        self.codes.is_empty()
    }

    /// Reads a code and returns its rank, or `None` at the end of the packet.
    #[inline]
    fn read_rank(&self, reader: &mut BitReader<'_>) -> Option<usize> {
        let bits = reader.peek();
        let &entry = self.table.get((bits & ((1 << self.table_bits) - 1)) as usize)?;
        let length = entry & ((1 << LENGTH_BITS) - 1);
        let rank = (entry >> LENGTH_BITS) as usize;
        if length == 0 {
            return self.read_long(reader, bits, rank);
        }
        reader.skip(length)?;
        Some(rank)
    }

    #[inline(never)]
    fn read_long(&self, reader: &mut BitReader<'_>, bits: u32, range: usize) -> Option<usize> {
        let (start, end) = self.ranges[range];
        let (start, end) = (start as usize, end as usize);
        let bits = bits.reverse_bits();
        // The codes cover all the values, so this is the only one that fits.
        let rank = start + self.codes[start..end].partition_point(|&code| code <= bits) - 1;
        reader.skip(self.lengths[rank].into())?;
        Some(rank)
    }

    /// Reads a code and returns its entry, or `None` at the end of the packet.
    #[inline]
    pub(crate) fn read_entry(&self, reader: &mut BitReader<'_>) -> Option<u32> {
        let rank = self.read_rank(reader)?;
        self.entries.get(rank).copied()
    }

    /// Reads a code and returns its vector, or `None` at the end of the packet.
    #[inline]
    pub(crate) fn read_vector(&self, reader: &mut BitReader<'_>) -> Option<&[f32]> {
        let start = self.read_rank(reader)? * self.dimensions;
        self.values.get(start..start + self.dimensions)
    }

    /// Reads vectors and adds them to `out`, one after the other. The last one can be too long. Returns `None` at the end of the
    /// packet.
    #[inline]
    pub(crate) fn add_vectors(&self, reader: &mut BitReader<'_>, out: &mut [f32]) -> Option<()> {
        match self.dimensions {
            1 => self.add_vectors_of::<1>(reader, out),
            2 => self.add_vectors_of::<2>(reader, out),
            4 => self.add_vectors_of::<4>(reader, out),
            8 => self.add_vectors_of::<8>(reader, out),
            dimensions => {
                for out in out.chunks_mut(dimensions) {
                    for (out, value) in out.iter_mut().zip(self.read_vector(reader)?) {
                        *out += value;
                    }
                }
                Some(())
            }
        }
    }

    #[inline]
    fn add_vectors_of<const N: usize>(&self, reader: &mut BitReader<'_>, out: &mut [f32]) -> Option<()> {
        let mut chunks = out.chunks_exact_mut(N);
        for out in &mut chunks {
            let start = self.read_rank(reader)? * N;
            let values: &[f32; N] = self.values.get(start..start + N)?.try_into().ok()?;
            let out: &mut [f32; N] = out.try_into().ok()?;
            for (out, value) in out.iter_mut().zip(values) {
                *out += value;
            }
        }
        let rest = chunks.into_remainder();
        if !rest.is_empty() {
            for (out, value) in rest.iter_mut().zip(self.read_vector(reader)?) {
                *out += value;
            }
        }
        Some(())
    }
}

/// Reads the length of each code. It is 0 for the entries that are not used.
fn parse_lengths(reader: &mut BitReader<'_>, count: usize) -> Option<Vec<u8>> {
    let is_ordered = reader.read_flag()?;
    if is_ordered {
        let mut lengths = Vec::with_capacity(count);
        let mut length = reader.read(5)? + 1;
        while lengths.len() < count {
            let left = count - lengths.len();
            let same = reader.read(bit_width(left as u32))?;
            if length > 32 || same as usize > left || (same > 0 && (same - 1) >> (length - 1) > 1) {
                return None;
            }
            lengths.resize(lengths.len() + same as usize, length as u8);
            length += 1;
        }
        return Some(lengths);
    }
    let is_sparse = reader.read_flag()?;
    if count * if is_sparse { 1 } else { 5 } > reader.bits_left() {
        return None;
    }
    let read_length = |_| {
        if is_sparse && !reader.read_flag()? {
            Some(0)
        } else {
            Some(reader.read(5)? as u8 + 1)
        }
    };
    (0..count).map(read_length).collect()
}

/// Gives a code to each length that is not 0: always the lowest one that is free. The codes are in the highest bits. Returns `None`
/// if they do not cover exactly all the values.
fn assign_codes(lengths: &[u8]) -> Option<Vec<u32>> {
    let used = lengths.iter().filter(|&&length| length > 0);
    if used.clone().eq(&[1]) {
        return Some(vec![0]); // An extension of the specification: a single code, of one bit.
    }
    // For each length, the lowest code that is free, if there is one. The free codes are those and the higher ones that end
    // where a shorter one starts: at most one code of each length is needed to describe them.
    let mut free = [None; 33];
    free[0] = Some(0u32);
    let mut codes = Vec::with_capacity(used.clone().count());
    for &length in used {
        let length = usize::from(length);
        // Split the longest free code that is not longer than this one. It is also the lowest that has room.
        let from = (0..=length).rev().find(|&length| free[length].is_some())?;
        let code = free[from].take()?;
        for (split, free) in free.iter_mut().enumerate().take(length + 1).skip(from + 1) {
            *free = Some(code | 1 << (32 - split));
        }
        codes.push(code);
    }
    (codes.is_empty() || free.iter().all(Option::is_none)).then_some(codes)
}

/// How to compute the vectors.
struct Lookup {
    minimum: f32,
    delta: f32,
    /// Each value is added to the one before.
    is_sequence: bool,
    /// The numbers from which the values are made.
    multiplicands: Vec<u16>,
    /// Whether the vectors are all the combinations of the multiplicands, instead of a list.
    is_lattice: bool,
}

impl Lookup {
    /// Returns `Some(None)` if the codebook has no vectors.
    fn parse(reader: &mut BitReader<'_>, dimensions: usize, entry_count: usize) -> Option<Option<Self>> {
        let is_lattice = match reader.read(4)? {
            0 => return Some(None),
            1 => true,
            2 => false,
            _ => return None,
        };
        let minimum = unpack_float(reader.read(32)?);
        let delta = unpack_float(reader.read(32)?);
        let bits = reader.read(4)? + 1;
        let is_sequence = reader.read_flag()?;
        let count = if is_lattice {
            lattice_side(entry_count, dimensions)
        } else {
            entry_count * dimensions
        };
        if count * bits as usize > reader.bits_left() {
            return None;
        }
        let multiplicands = (0..count).map(|_| reader.read(bits).map(|value| value as u16));
        Some(Some(Self {
            minimum,
            delta,
            is_sequence,
            multiplicands: multiplicands.collect::<Option<_>>()?,
            is_lattice,
        }))
    }

    fn push_vector(&self, entry: usize, dimensions: usize, out: &mut Vec<f32>) {
        let mut last = 0.0;
        let mut quotient = entry;
        for i in 0..dimensions {
            let multiplicand = if self.is_lattice {
                let index = quotient % self.multiplicands.len();
                quotient /= self.multiplicands.len();
                self.multiplicands[index]
            } else {
                self.multiplicands[entry * dimensions + i]
            };
            let value = f64::from(multiplicand) * f64::from(self.delta) + f64::from(self.minimum) + f64::from(last);
            let value = value as f32;
            if self.is_sequence {
                last = value;
            }
            out.push(value);
        }
    }
}

/// The largest number whose power `dimensions` is not more than `entry_count`.
fn lattice_side(entry_count: usize, dimensions: usize) -> usize {
    if dimensions == 0 || entry_count == 0 {
        return 0;
    }
    let fits = |side: usize| {
        let mut left = entry_count;
        // After 24 divisions, only a side of 1 is left.
        (0..dimensions.min(24)).all(|_| {
            left /= side;
            left > 0
        })
    };
    let (mut low, mut high) = (1, entry_count + 1);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if fits(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

/// Converts a number that has 21 bits, an exponent and a sign.
fn unpack_float(bits: u32) -> f32 {
    let mantissa = f64::from(bits & 0x1f_ffff);
    let exponent = (bits >> 21 & 0x3ff) as i32 - 788;
    let value = mantissa * 2f64.powi(exponent.clamp(-63, 63)); // The limits are those of libvorbis.
    if bits >> 31 != 0 {
        -value as f32
    } else {
        value as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(lengths: &[u8]) -> Option<Vec<u32>> {
        assign_codes(lengths)
    }

    #[test]
    fn codes_are_those_of_the_specification() {
        let lengths = [2, 4, 4, 4, 4, 2, 3, 3];
        let expected = [0b00, 0b0100, 0b0101, 0b0110, 0b0111, 0b10, 0b110, 0b111];
        let expected: Vec<u32> = (expected.iter().zip(lengths))
            .map(|(code, length)| code << (32 - length))
            .collect();
        assert_eq!(codes(&lengths), Some(expected));
    }

    #[test]
    fn codes_must_cover_everything() {
        assert_eq!(codes(&[1, 2]), None, "11 is not used");
        assert_eq!(codes(&[1, 1, 1]), None, "too many");
        assert_eq!(codes(&[2]), None);
        assert_eq!(codes(&[1]), Some(vec![0]), "an exception");
        assert_eq!(codes(&[0, 1, 0]), Some(vec![0]));
        assert_eq!(codes(&[1, 0, 1]), Some(vec![0, 1 << 31]));
        assert_eq!(codes(&[]), Some(vec![]));
        assert_eq!(codes(&[32, 32, 31, 30, 29]), None);
    }

    #[test]
    fn side_of_the_lattice() {
        assert_eq!(lattice_side(81, 4), 3);
        assert_eq!(lattice_side(80, 4), 2);
        assert_eq!(lattice_side(1, 100), 1);
        assert_eq!(lattice_side(0xff_ffff, 1), 0xff_ffff);
        assert_eq!(lattice_side(0, 2), 0);
        for dimensions in 1..12usize {
            for entries in 1..2000usize {
                let side = lattice_side(entries, dimensions);
                assert!(side.pow(dimensions as u32) <= entries);
                assert!((side + 1).pow(dimensions as u32) > entries);
            }
        }
    }

    #[test]
    fn floats() {
        assert_eq!(unpack_float(0).to_bits(), 0);
        assert_eq!(unpack_float(788 << 21 | 3), 3.0);
        assert_eq!(unpack_float(1 << 31 | 787 << 21 | 3), -1.5);
        assert_eq!(unpack_float(0x3ff << 21 | 1), 2f32.powi(63), "limited");
    }
}
