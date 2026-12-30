//! The boolean encoder (`vpx_dsp/bitwriter`) and the plain bit writer of the uncompressed header.

use std::collections::TryReserveError;

use crate::codec::boolcoder::normalized;

/// Arithmetic coder that appends to its own buffer.
#[derive(Default)]
pub struct BoolEncoder {
    /// Start of the current range. The eight lowest bits still change with each symbol. Those above are done, except for a
    /// carry.
    low: u64,
    range: u32,
    /// Number of bits that are done.
    done: u32,
    out: Vec<u8>,
    /// Why some bytes are missing, if there was not enough memory.
    error: Option<TryReserveError>,
}

/// Number of bits that go to the buffer at once. `low` also has room for the others, for a shift, and for a carry.
const WRITTEN: u32 = 48;

impl BoolEncoder {
    /// Starts with the marker bit that every partition has.
    pub fn new(out: Vec<u8>) -> Self {
        let mut encoder = BoolEncoder {
            low: 0,
            range: 255,
            done: 0,
            out,
            error: None,
        };
        encoder.out.clear();
        encoder.write_bit(false);
        encoder
    }

    /// Writes one symbol whose probability of being false is `prob / 256`.
    #[inline(always)]
    pub fn write(&mut self, bit: bool, prob: u8) {
        let split = 1 + (((self.range - 1) * u32::from(prob)) >> 8);
        let (start, range) = if bit { (split, self.range - split) } else { (0, split) };
        let (range, shift) = normalized(range);
        self.range = range;
        self.low = (self.low + u64::from(start)) << shift;
        self.done += shift;
        if self.done >= WRITTEN {
            self.flush();
        }
    }

    /// Moves the first bits that are done to the buffer.
    #[inline(always)]
    fn flush(&mut self) {
        self.done -= WRITTEN;
        let bits = self.low >> (8 + self.done);
        self.low &= (1 << (8 + self.done)) - 1;
        append(&mut self.out, &mut self.error, bits);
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
    ///
    /// Fails if there was not enough memory for all the bytes.
    pub fn finish(mut self) -> Result<Vec<u8>, TryReserveError> {
        for _ in 0..32 {
            self.write_bit(false);
        }
        // The last two bytes only have padding, and libvpx does not write them.
        let bytes = self.done / 8;
        self.low <<= WRITTEN - self.done;
        self.done = WRITTEN;
        self.flush();
        if let Some(error) = self.error {
            return Err(error);
        }
        self.out
            .truncate(self.out.len() + bytes as usize - WRITTEN as usize / 8 - 2);
        if self.out.last().is_some_and(|byte| byte & 0xe0 == 0xc0) {
            self.out.push(0);
        }
        Ok(self.out)
    }
}

/// Adds bits, and a carry above them, to the buffer.
///
/// It does not take the encoder, so that one that is a local variable can stay in registers.
fn append(out: &mut Vec<u8>, error: &mut Option<TryReserveError>, bits: u64) {
    const BYTES: usize = WRITTEN as usize / 8;
    if bits >> WRITTEN != 0 {
        for byte in out.iter_mut().rev() {
            *byte = byte.wrapping_add(1);
            if *byte != 0 {
                break;
            }
        }
    }
    match out.try_reserve(BYTES) {
        Ok(()) => out.extend_from_slice(&bits.to_be_bytes()[8 - BYTES..]),
        Err(new) => *error = Some(new),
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
        let data = encoder.finish().expect("there is enough memory");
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
            let data = encoder.finish().expect("there is enough memory");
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
