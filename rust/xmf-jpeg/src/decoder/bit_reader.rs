//! Bits of a scan.

/// Reads the bits between two markers. After the end, reads zeros.
///
/// It is passed and returned by value where it matters, so that its fields can stay in registers.
#[derive(Debug, Clone)]
pub(super) struct BitReader<'a> {
    /// What is not in `bits` yet.
    data: &'a [u8],
    /// The next bits, from the highest one. The others are zeros.
    bits: u64,
    /// Number of bits in `bits`.
    count: u32,
    /// Number of zeros that were added to `count` after the end.
    padding: u32,
    /// A code is not in its table.
    is_corrupt: bool,
}

impl<'a> BitReader<'a> {
    /// Number of bits that [`refill`](Self::refill) guarantees.
    pub(super) const REFILLED: u32 = 32;

    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bits: 0,
            count: 0,
            padding: 0,
            is_corrupt: false,
        }
    }

    /// The data from the next marker, or from somewhere before it if the bits were not all read.
    pub(super) fn rest(&self) -> &'a [u8] {
        self.data
    }

    /// Whether more bits were read than there are.
    pub(super) fn is_past_end(&self) -> bool {
        self.padding > self.count
    }

    pub(super) fn is_corrupt(&self) -> bool {
        self.is_corrupt
    }

    pub(super) fn set_corrupt(&mut self) {
        self.is_corrupt = true;
    }

    /// Makes at least [`REFILLED`](Self::REFILLED) bits available.
    #[inline(always)]
    pub(super) fn refill(&mut self) {
        if self.count < Self::REFILLED {
            self.fill();
        }
    }

    #[inline(always)]
    fn fill(&mut self) {
        const LOWEST: u64 = 0x0101_0101_0101_0101;
        const HIGHEST: u64 = 0x8080_8080_8080_8080;

        if let Some(Ok(bytes)) = self.data.get(..8).map(<[u8; 8]>::try_from) {
            let next = u64::from_be_bytes(bytes);
            // Whether a byte is 0xff, which is the start of a marker, or has a zero after it.
            if (!next).wrapping_sub(LOWEST) & next & HIGHEST == 0 {
                self.bits |= next >> self.count;
                let len = (63 - self.count) / 8;
                self.data = &self.data[len as usize..];
                self.count += len * 8;
                // The bits that are not counted would be there twice.
                self.bits &= !(u64::MAX >> self.count);
                return;
            }
        }
        // Each field by value, so that the compiler can keep them in registers.
        let (data, bits, count, padding) = fill_from_bytes(self.data, self.count);
        self.data = data;
        self.bits |= bits;
        self.count = count;
        self.padding += padding;
    }

    /// The next bits, without reading them. `len` is between 1 and 32.
    #[inline(always)]
    pub(super) fn peek(&self, len: u32) -> usize {
        (self.bits >> (64 - len)) as usize
    }

    #[inline(always)]
    pub(super) fn skip(&mut self, len: u32) {
        self.bits <<= len;
        self.count -= len;
    }

    /// Reads a number of up to 16 bits.
    #[inline(always)]
    pub(super) fn read(&mut self, len: u32) -> u32 {
        // In two steps, because `len` can be zero.
        let value = (self.bits >> 1 >> (63 - len)) as u32;
        self.skip(len);
        value
    }

    /// Reads one bit, after a refill if needed.
    #[inline(always)]
    pub(super) fn read_bit(&mut self) -> bool {
        if self.count == 0 {
            self.fill();
        }
        let is_set = self.bits >> 63 != 0;
        self.skip(1);
        is_set
    }
}

/// Returns the rest of the data, the next bits from the position `count`, the new `count`, and how many are added zeros.
#[cold]
#[inline(never)]
fn fill_from_bytes(mut data: &[u8], mut count: u32) -> (&[u8], u64, u32, u32) {
    let mut bits = 0;
    while count <= 56 {
        let (byte, rest) = match *data {
            [0xff, ref rest @ ..] => {
                // Several 0xff in a row are the same as one.
                let next = rest.iter().position(|&byte| byte != 0xff).unwrap_or(rest.len());
                match rest[next..] {
                    [0, ref rest @ ..] => (0xff, rest),
                    // A marker, or the end of the file.
                    _ => return (data, bits, 64, 64 - count),
                }
            }
            [byte, ref rest @ ..] => (byte, rest),
            [] => return (data, bits, 64, 64 - count),
        };
        bits |= u64::from(byte) << (56 - count);
        count += 8;
        data = rest;
    }
    (data, bits, count, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(data: &[u8], len: u32) -> Vec<u32> {
        let mut reader = BitReader::new(data);
        let mut values = Vec::new();
        loop {
            reader.refill();
            let value = reader.read(len);
            if reader.is_past_end() {
                return values;
            }
            values.push(value);
        }
    }

    #[test]
    fn bits_are_read_from_the_highest_one() {
        assert_eq!(
            read_all(&[0b1010_0110, 0b0101_1111], 4),
            [0b1010, 0b0110, 0b0101, 0b1111]
        );
        let bytes: Vec<u8> = (0..200).collect();
        assert_eq!(read_all(&bytes, 8), (0..200).collect::<Vec<_>>());
        let pairs: Vec<_> = bytes
            .chunks(2)
            .map(|pair| u32::from(pair[0]) << 8 | u32::from(pair[1]))
            .collect();
        assert_eq!(read_all(&bytes, 16), pairs);
    }

    #[test]
    fn zeros_after_0xff_are_ignored() {
        for before in 0..12 {
            let mut data = vec![1; before];
            data.extend([0xff, 0, 0xff, 0xff, 0, 2, 3, 4, 5, 6, 7, 8, 9, 0xff, 0xd9, 10, 11]);
            let mut expected = vec![1; before];
            expected.extend([0xff, 0xff, 2, 3, 4, 5, 6, 7, 8, 9]);
            assert_eq!(read_all(&data, 8), expected);
        }
    }

    #[test]
    fn numbers_can_have_no_bit() {
        let mut reader = BitReader::new(&[0xf0]);
        reader.refill();
        assert_eq!(reader.read(0), 0);
        assert_eq!(reader.read(5), 0b11110);
        assert!(!reader.is_past_end());
        reader.read(4);
        assert!(reader.is_past_end());
    }
}
