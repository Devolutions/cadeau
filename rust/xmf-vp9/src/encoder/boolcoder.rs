//! The boolean encoder (`vpx_dsp/bitwriter`) and the plain bit writer of the uncompressed header.

/// Arithmetic coder that appends to its own buffer.
pub struct BoolEncoder {
    low: u32,
    range: u32,
    count: i32,
    out: Vec<u8>,
}

impl BoolEncoder {
    /// Starts with the marker bit that every partition has.
    pub fn new(out: Vec<u8>) -> Self {
        let mut encoder = BoolEncoder {
            low: 0,
            range: 255,
            count: -24,
            out,
        };
        encoder.out.clear();
        encoder.write_bit(false);
        encoder
    }

    /// Writes one symbol whose probability of being false is `prob / 256`.
    #[inline]
    pub fn write(&mut self, bit: bool, prob: u8) {
        let split = 1 + (((self.range - 1) * u32::from(prob)) >> 8);
        let range = if bit {
            self.low = self.low.wrapping_add(split);
            self.range - split
        } else {
            split
        };
        let mut shift = (range.leading_zeros() - 24) as i32;
        self.range = range << shift;
        self.count += shift;
        if self.count >= 0 {
            let offset = shift - self.count;
            if (self.low << (offset - 1)) & 0x8000_0000 != 0 {
                self.carry();
            }
            self.out.push((self.low >> (24 - offset)) as u8);
            self.low = (self.low << offset) & 0x00ff_ffff;
            shift = self.count;
            self.count -= 8;
        }
        self.low <<= shift;
    }

    fn carry(&mut self) {
        for byte in self.out.iter_mut().rev() {
            *byte = byte.wrapping_add(1);
            if *byte != 0 {
                break;
            }
        }
    }

    #[inline]
    pub fn write_bit(&mut self, bit: bool) {
        self.write(bit, 128);
    }

    pub fn write_literal(&mut self, value: u32, bits: u32) {
        for bit in (0..bits).rev() {
            self.write_bit((value >> bit) & 1 != 0);
        }
    }

    /// Flushes the coder. The padding byte keeps the end from looking like a superframe marker.
    pub fn finish(mut self) -> Vec<u8> {
        for _ in 0..32 {
            self.write_bit(false);
        }
        if self.out.last().is_some_and(|byte| byte & 0xe0 == 0xc0) {
            self.out.push(0);
        }
        self.out
    }
}

/// Most significant bit first.
#[derive(Default)]
pub struct BitWriter {
    out: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    pub fn write_bit(&mut self, bit: bool) {
        if self.bits % 8 == 0 {
            self.out.push(0);
        }
        if bit {
            if let Some(byte) = self.out.last_mut() {
                *byte |= 0x80 >> (self.bits % 8);
            }
        }
        self.bits += 1;
    }

    pub fn write_literal(&mut self, value: u32, bits: u32) {
        for bit in (0..bits).rev() {
            self.write_bit((value >> bit) & 1 != 0);
        }
    }

    pub fn finish(self) -> Vec<u8> {
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::boolcoder::BoolDecoder;

    #[test]
    fn decoder_reads_back_the_symbols() {
        let mut state = 0x1234_5678u32;
        let symbols: Vec<(bool, u8)> = (0..20_000)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let prob = ((state >> 8) as u8).max(1);
                ((state >> 16) as u8 >= prob, prob)
            })
            .collect();
        let mut encoder = BoolEncoder::new(Vec::new());
        for &(bit, prob) in &symbols {
            encoder.write(bit, prob);
        }
        let data = encoder.finish();
        let mut decoder = BoolDecoder::new(&data).expect("the marker bit is valid");
        for (i, &(bit, prob)) in symbols.iter().enumerate() {
            assert_eq!(decoder.read_bool(prob), bit, "symbol {i}");
        }
    }

    #[test]
    fn end_never_looks_like_a_superframe() {
        for value in 0..4096 {
            let mut encoder = BoolEncoder::new(Vec::new());
            encoder.write_literal(value, 12);
            let data = encoder.finish();
            assert_ne!(data[data.len() - 1] & 0xe0, 0xc0, "{value}");
        }
    }

    #[test]
    fn bit_writer_is_msb_first() {
        let mut writer = BitWriter::default();
        writer.write_literal(0b101, 3);
        writer.write_literal(0x1ff, 9);
        assert_eq!(writer.finish(), [0b1011_1111, 0b1111_0000]);
    }
}
