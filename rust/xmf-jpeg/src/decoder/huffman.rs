//! Huffman codes.

use crate::decoder::bit_reader::BitReader;
use crate::error::{DecodeError, Result};
use crate::tables::TableSpec;

/// Codes of up to this length are found with one look.
const LOOKUP_BITS: u32 = 10;

/// Decodes the symbols, and the numbers after them.
///
/// The high half of a symbol is a number of zero coefficients, and the low half the number of bits that follow it. They
/// give the next coefficient.
#[derive(Debug, Clone)]
pub(super) struct DecodingTable {
    /// See [`Entry`].
    lookup: [Entry; 1 << LOOKUP_BITS],
    /// The largest code of each length, or -1.
    last_codes: [i32; 17],
    /// What gives the index of the symbol of a code of each length, once added to it.
    offsets: [i32; 17],
    symbols: [u8; 256],
}

/// What starts with some bits.
///
/// The lowest byte is the number of bits to skip, or 0 if the code is longer than [`LOOKUP_BITS`]. The next one is the
/// symbol. The others are the coefficient, or 0 if there is none or if its bits must still be read.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Entry(u32);

impl Entry {
    #[inline(always)]
    fn new(len: u32, symbol: u8, value: i16) -> Self {
        Self(len | u32::from(symbol) << 8 | u32::from(value as u16) << 16)
    }

    #[inline(always)]
    fn len(self) -> u32 {
        self.0 & 0xff
    }

    /// Number of zeros before the coefficient.
    #[inline(always)]
    pub(super) fn run(self) -> usize {
        (self.0 >> 12 & 15) as usize
    }

    /// Number of bits of the coefficient.
    #[inline(always)]
    pub(super) fn size(self) -> u32 {
        self.0 >> 8 & 15
    }

    #[inline(always)]
    pub(super) fn value(self) -> i16 {
        (self.0 >> 16) as i16
    }
}

/// Returns the coefficient for the `size` bits after its symbol. The first bit is set for positive numbers.
#[inline(always)]
fn extend(bits: u32, size: u32) -> i16 {
    let is_negative = (bits << 1 >> size) ^ 1;
    // Negative numbers are one less than the number whose bits are the opposite.
    (bits as i32 - ((is_negative << size) - is_negative) as i32) as i16
}

impl DecodingTable {
    /// `max_symbol` is the largest one that has a meaning.
    pub(super) fn new(spec: &TableSpec, max_symbol: u8) -> Result<Self> {
        const INVALID: DecodeError = DecodeError::Corrupt("invalid Huffman table");

        let mut table = Self {
            lookup: [Entry::default(); 1 << LOOKUP_BITS],
            last_codes: [-1; 17],
            offsets: [0; 17],
            symbols: spec.symbols,
        };
        let mut code = 0u32;
        let mut index = 0;
        for (len, &count) in (1..).zip(&spec.counts) {
            let count = u32::from(count);
            let symbols = spec.symbols.get(index..index + count as usize).ok_or(INVALID)?;
            if symbols.iter().any(|&symbol| symbol > max_symbol) {
                return Err(INVALID);
            }
            if count > 0 {
                // No code has only ones.
                if code + count >= 1 << len {
                    return Err(INVALID);
                }
                table.offsets[len as usize] = index as i32 - code as i32;
                table.last_codes[len as usize] = (code + count - 1) as i32;
                if len <= LOOKUP_BITS {
                    for (code, &symbol) in (code..).zip(symbols) {
                        table.add_to_lookup(code, len, symbol);
                    }
                }
            }
            code = (code + count) << 1;
            index += count as usize;
        }
        Ok(table)
    }

    fn add_to_lookup(&mut self, code: u32, len: u32, symbol: u8) {
        let size = u32::from(symbol & 15);
        let free = LOOKUP_BITS - len;
        let entries = &mut self.lookup[(code << free) as usize..][..1 << free];
        if size == 0 || size > free {
            entries.fill(Entry::new(len, symbol, 0));
            return;
        }
        for (bits, entries) in (0..).zip(entries.chunks_exact_mut(1 << (free - size))) {
            entries.fill(Entry::new(len + size, symbol, extend(bits, size)));
        }
    }

    /// Reads a symbol. Its value is zero if there are still bits to read. The bits must be available.
    #[inline(always)]
    pub(super) fn read(&self, reader: &mut BitReader<'_>) -> Entry {
        let entry = self.lookup[reader.peek(LOOKUP_BITS)];
        if entry.len() == 0 {
            let (len, symbol) = self.find_long(reader.peek(16) as i32);
            if len == 0 {
                reader.set_corrupt();
            }
            reader.skip(len);
            return Entry::new(0, symbol, 0);
        }
        reader.skip(entry.len());
        entry
    }

    /// Reads a symbol and its coefficient. The bits must be available.
    #[inline(always)]
    pub(super) fn read_with_value(&self, reader: &mut BitReader<'_>) -> (Entry, i16) {
        let entry = self.read(reader);
        if entry.value() != 0 || entry.size() == 0 {
            return (entry, entry.value());
        }
        let bits = reader.read(entry.size());
        (entry, extend(bits, entry.size()))
    }

    /// Returns the length and the symbol of the code at the start of 16 bits, or zeros if there is none.
    #[cold]
    #[inline(never)]
    fn find_long(&self, bits: i32) -> (u32, u8) {
        for len in LOOKUP_BITS + 1..=16 {
            let code = bits >> (16 - len);
            if code <= self.last_codes[len as usize] {
                let index = code + self.offsets[len as usize];
                return (len, self.symbols[index as usize & 0xff]);
            }
        }
        (0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::DEFAULT_AC;

    #[test]
    fn numbers_have_a_sign() {
        assert_eq!([extend(0, 1), extend(1, 1)], [-1, 1]);
        assert_eq!([0, 1, 2, 3].map(|bits| extend(bits, 2)), [-3, -2, 2, 3]);
        assert_eq!(
            [extend(0, 15), extend(0x3fff, 15), extend(0x7fff, 15)],
            [-32767, -16384, 32767]
        );
    }

    #[test]
    fn default_tables_are_read() {
        for spec in &DEFAULT_AC {
            let table = DecodingTable::new(spec, 255).expect("a valid table");
            let mut code = 0u32;
            let mut symbols = spec.symbols.iter();
            for (len, &count) in (1..).zip(&spec.counts) {
                for &symbol in symbols.by_ref().take(count.into()) {
                    let size = u32::from(symbol & 15);
                    for bits in [0, 1, (1 << size) - 1] {
                        if bits >> size != 0 {
                            continue;
                        }
                        let data = u64::from((code << size) | bits) << (64 - len - size);
                        // The numbers are not all without 0xff.
                        let data: Vec<u8> = data
                            .to_be_bytes()
                            .iter()
                            .flat_map(|&byte| if byte == 0xff { vec![byte, 0] } else { vec![byte] })
                            .collect();
                        let mut reader = BitReader::new(&data);
                        reader.refill();
                        let (entry, value) = table.read_with_value(&mut reader);
                        assert_eq!((entry.run() << 4 | entry.size() as usize) as u8, symbol);
                        assert_eq!(value, if size == 0 { 0 } else { extend(bits, size) });
                        assert!(!reader.is_corrupt());
                    }
                    code += 1;
                }
                code <<= 1;
            }
        }
    }

    #[test]
    fn invalid_tables_are_errors() {
        let new = |counts, symbols: &[u8]| DecodingTable::new(&TableSpec::new(counts, symbols), 15).is_ok();
        let mut counts = [0; 16];
        counts[0] = 1;
        assert!(new(counts, &[3]));
        assert!(!new(counts, &[16]), "symbol");
        counts[0] = 2;
        assert!(!new(counts, &[1, 2]), "only ones");
        assert!(
            !new([0, 0, 0, 0, 0, 0, 0, 0, 100, 200, 0, 0, 0, 0, 0, 0], &[]),
            "too many codes"
        );
    }

    #[test]
    fn unknown_codes_are_noticed() {
        let table = DecodingTable::new(&DEFAULT_AC[0], 255).expect("a valid table");
        let mut reader = BitReader::new(&[0xff, 0, 0xff, 0, 0, 0]);
        reader.refill();
        table.read(&mut reader);
        assert!(reader.is_corrupt());
    }
}
