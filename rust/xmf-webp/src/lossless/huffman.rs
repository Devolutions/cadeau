//! Tables that decode Huffman codes.

use super::bit_reader::BitReader;
use super::MAX_CODE_LEN;

/// Number of bits that choose an entry of the first level.
const ROOT_BITS: u32 = 8;

/// Most symbols of an alphabet: those of the green component, with the largest color cache.
pub(super) const MAX_SYMBOLS: usize = super::LITERALS + super::LENGTH_PREFIXES + (1 << super::MAX_CACHE_BITS);

/// An entry of a table.
///
/// If `len` is more than [`ROOT_BITS`], `value` is where the second level is from the start of the table, and the next
/// `len - ROOT_BITS` bits choose its entry.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Code {
    pub(super) value: u16,
    pub(super) len: u8,
}

/// Where a table is in the vector of all tables.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Tree {
    pub(super) start: u32,
    /// Bits that choose an entry of the first level. Zero if there is only one symbol, which takes no bits.
    pub(super) mask: u32,
}

impl Tree {
    /// The entry of the first level for the next bits.
    #[inline]
    pub(super) fn root(self, codes: &[Code], bits: u32) -> Code {
        codes[(self.start + (bits & self.mask)) as usize]
    }

    /// Reads a symbol, of at most 15 bits. They must be available.
    #[inline]
    pub(super) fn read(self, codes: &[Code], reader: &mut BitReader<'_>) -> usize {
        let bits = reader.peek();
        let mut code = self.root(codes, bits);
        let len = u32::from(code.len);
        if len > ROOT_BITS {
            let index = bits >> ROOT_BITS & ((1 << (len - ROOT_BITS)) - 1);
            reader.skip(ROOT_BITS);
            code = codes[self.start as usize + usize::from(code.value) + index as usize];
        }
        reader.skip(code.len.into());
        code.value.into()
    }

    /// Whether there is only one symbol.
    pub(super) fn is_trivial(self) -> bool {
        self.mask == 0
    }
}

/// Adds the table of a code to `codes`, from the length of the code of each symbol. Zero is for unused symbols.
///
/// Returns `None` if the lengths are not those of a complete code.
pub(super) fn build(lens: &[u8], codes: &mut Vec<Code>) -> Option<Tree> {
    let start = codes.len();
    let mut counts = [0usize; MAX_CODE_LEN + 1];
    for &len in lens {
        counts[usize::from(len)] += 1;
    }
    counts[0] = 0;
    if (1..MAX_CODE_LEN).any(|len| counts[len] > 1 << len) {
        return None;
    }

    // Symbols by length, then by value.
    let mut sorted = [0u16; MAX_SYMBOLS];
    let mut offsets = [0; MAX_CODE_LEN + 1];
    let mut total = 0;
    for (offset, count) in offsets.iter_mut().zip(counts) {
        *offset = total;
        total += count;
    }
    for (symbol, &len) in (0..).zip(lens) {
        if len > 0 {
            let offset = &mut offsets[usize::from(len)];
            sorted[*offset] = symbol;
            *offset += 1;
        }
    }
    let start_index = u32::try_from(start).ok()?;
    if total <= 1 {
        codes.push(Code {
            value: sorted[0],
            len: 0,
        });
        return (total == 1).then_some(Tree {
            start: start_index,
            mask: 0,
        });
    }

    let max_len = (1..=MAX_CODE_LEN).rfind(|&len| counts[len] > 0)?;
    let root_bits = (max_len as u32).min(ROOT_BITS);
    let mask = (1 << root_bits) - 1;
    codes.resize(start + (1 << root_bits), Code::default());

    let mut symbols = sorted[..total].iter();
    // The next code, whose bits are reversed.
    let mut key = 0u32;
    // Codes that are neither used nor the start of a longer one.
    let mut open = 1usize;
    // First level entry of the current second level table, whose start and size follow.
    let mut low = u32::MAX;
    let mut table = start;
    let mut table_bits = root_bits;
    for len in 1..=max_len {
        open = (open << 1).checked_sub(counts[len])?;
        let len = len as u32;
        while counts[len as usize] > 0 {
            let &value = symbols.next()?;
            let (first, code_len) = if len <= root_bits {
                (key, len)
            } else {
                if key & mask != low {
                    low = key & mask;
                    table = codes.len();
                    table_bits = second_level_bits(&counts, len as usize);
                    codes.resize(table + (1 << table_bits), Code::default());
                    codes[start + low as usize] = Code {
                        value: (table - start) as u16,
                        len: (table_bits + ROOT_BITS) as u8,
                    };
                }
                (key >> ROOT_BITS, len - ROOT_BITS)
            };
            let code = Code {
                value,
                len: code_len as u8,
            };
            for entry in codes[table..table + (1 << table_bits)][first as usize..]
                .iter_mut()
                .step_by(1 << code_len)
            {
                *entry = code;
            }
            key = next_key(key, len);
            counts[len as usize] -= 1;
        }
    }
    (open == 0).then_some(Tree {
        start: start_index,
        mask,
    })
}

/// Size of the second level table for the next code, of `len` bits. `counts` has the codes that remain.
fn second_level_bits(counts: &[usize; MAX_CODE_LEN + 1], len: usize) -> u32 {
    let mut left = 1usize << (len as u32 - ROOT_BITS);
    let mut len = len;
    while len < MAX_CODE_LEN {
        if left <= counts[len] {
            break;
        }
        left = (left - counts[len]) << 1;
        len += 1;
    }
    len as u32 - ROOT_BITS
}

/// The code after `key`, both with their bits reversed.
fn next_key(key: u32, len: u32) -> u32 {
    let mut step = 1 << (len - 1);
    while key & step != 0 {
        step >>= 1;
    }
    if step == 0 {
        key
    } else {
        (key & (step - 1)) + step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbols_are_read_back() {
        // Lengths of a complete code, with a second level.
        let lens = [1, 0, 3, 3, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 12];
        let mut codes = vec![Code::default(); 3];
        let tree = build(&lens, &mut codes).expect("a complete code");
        // The canonical codes, from the shortest one.
        let mut code = 0u32;
        let mut last_len = 0;
        let mut order: Vec<usize> = (0..lens.len()).filter(|&symbol| lens[symbol] > 0).collect();
        order.sort_by_key(|&symbol| lens[symbol]);
        for symbol in order {
            let len = u32::from(lens[symbol]);
            code <<= len - last_len;
            last_len = len;
            let data = (code.reverse_bits() >> (32 - len)).to_le_bytes();
            let mut reader = BitReader::new(&data);
            reader.refill();
            assert_eq!(tree.read(&codes, &mut reader), symbol);
            assert_eq!(reader.take(24 - len), 0);
            code += 1;
        }
    }

    #[test]
    fn incomplete_codes_are_refused() {
        for lens in [&[0, 0][..], &[1, 2], &[1, 1, 1], &[2, 2, 2], &[15; 40]] {
            assert!(build(lens, &mut Vec::new()).is_none(), "{lens:?}");
        }
        // A single symbol takes no bits, whatever its length is.
        assert!(build(&[0, 9, 0], &mut Vec::new()).is_some_and(Tree::is_trivial));
    }
}
