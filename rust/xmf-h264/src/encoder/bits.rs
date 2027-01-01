//! Writing of bits, Exp-Golomb codes and NAL units.

/// Writes bits, most significant first.
#[derive(Debug, Default, Clone)]
pub(super) struct BitWriter {
    bytes: Vec<u8>,
    /// The last `count` bits, which are not in `bytes` yet.
    bits: u64,
    /// Below 32 between two calls.
    count: u32,
}

/// Position in a [`BitWriter`], to go back to.
#[derive(Debug, Clone, Copy)]
pub(super) struct BitMark {
    len: usize,
    bits: u64,
    count: u32,
}

impl BitWriter {
    pub(super) fn clear(&mut self) {
        self.bytes.clear();
        self.bits = 0;
        self.count = 0;
    }

    /// Makes room for this number of bytes, so that writing them does not allocate. Returns `None` if there is not
    /// enough memory.
    #[inline]
    pub(super) fn reserve(&mut self, len: usize) -> Option<()> {
        self.bytes.try_reserve(len).ok()
    }

    /// Number of bits written so far.
    #[inline]
    pub(super) fn position(&self) -> i32 {
        (self.bytes.len() as i32) * 8 + self.count as i32
    }

    /// Writes the `len` low bits of `value`, up to 32. The other bits must be zero.
    #[inline]
    pub(super) fn write(&mut self, len: u32, value: u32) {
        debug_assert!(len <= 32 && (len == 32 || value >> len == 0));
        self.bits = (self.bits << len) | u64::from(value);
        self.count += len;
        if self.count >= 32 {
            self.count -= 32;
            self.bytes
                .extend_from_slice(&((self.bits >> self.count) as u32).to_be_bytes());
        }
    }

    /// The same for up to 64 bits.
    #[inline]
    pub(super) fn write_long(&mut self, len: u32, value: u64) {
        if len > 32 {
            self.write(len - 32, (value >> 32) as u32);
            self.write(32, value as u32);
        } else {
            self.write(len, value as u32);
        }
    }

    #[inline]
    pub(super) fn flag(&mut self, value: bool) {
        self.write(1, u32::from(value));
    }

    /// Writes an unsigned Exp-Golomb code.
    #[inline]
    pub(super) fn ue(&mut self, value: u32) {
        let code = u64::from(value) + 1;
        let len = 64 - code.leading_zeros();
        self.write(len - 1, 0);
        if len > 32 {
            self.write(1, 1);
            self.write(32, code as u32);
        } else {
            self.write(len, code as u32);
        }
    }

    /// Writes a signed Exp-Golomb code.
    #[inline]
    pub(super) fn se(&mut self, value: i32) {
        self.ue(signed_code(value));
    }

    /// Writes the bit that ends a NAL unit, then zeros up to the next byte.
    pub(super) fn trailing_bits(&mut self) {
        self.write(1, 1);
        self.flush();
    }

    /// Writes ones up to the next byte.
    pub(super) fn align_with_ones(&mut self) {
        let missing = self.count.wrapping_neg() & 7;
        self.write(missing, (1 << missing) - 1);
        self.flush();
    }

    /// Adds whole bytes. The position must be at the start of a byte.
    pub(super) fn bytes(&mut self, bytes: &[u8]) {
        self.flush();
        self.bytes.extend_from_slice(bytes);
    }

    /// Writes zeros up to the next byte, and moves all the bits to the bytes.
    pub(super) fn flush(&mut self) {
        let missing = self.count.wrapping_neg() & 7;
        self.bits <<= missing;
        self.count += missing;
        while self.count > 0 {
            self.count -= 8;
            self.bytes.push((self.bits >> self.count) as u8);
        }
        self.bits = 0;
    }

    /// The bytes written so far. The bits must be flushed.
    pub(super) fn as_bytes(&self) -> &[u8] {
        debug_assert_eq!(self.count, 0);
        &self.bytes
    }

    /// The whole bytes that are written, without the last ones.
    pub(super) fn written(&self) -> &[u8] {
        &self.bytes
    }

    pub(super) fn mark(&self) -> BitMark {
        BitMark {
            len: self.bytes.len(),
            bits: self.bits,
            count: self.count,
        }
    }

    /// Removes what was written since `mark`.
    pub(super) fn rewind(&mut self, mark: BitMark) {
        self.bytes.truncate(mark.len);
        self.bits = mark.bits;
        self.count = mark.count;
    }
}

#[inline]
fn signed_code(value: i32) -> u32 {
    if value > 0 {
        ((value as u32) << 1) - 1
    } else {
        value.unsigned_abs() << 1
    }
}

/// Size in bits of an unsigned Exp-Golomb code.
#[inline]
pub(super) const fn ue_size(value: u32) -> u32 {
    let len = 32 - (value + 1).leading_zeros();
    2 * len - 1
}

/// Size in bits of a signed Exp-Golomb code.
#[inline]
pub(super) const fn se_size(value: i32) -> u32 {
    // The code of a positive value is one below the one of the negative value, which has the same size.
    let last = 2 * value.unsigned_abs() + 1;
    2 * (31 - last.leading_zeros()) + 1
}

/// Types of NAL units that the encoder writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NalType {
    Slice = 1,
    IdrSlice = 5,
    Information = 6,
    Sps = 7,
    Pps = 8,
}

/// Appends a NAL unit with its start code, and with the bytes that prevent false start codes.
///
/// Returns `None` if there is not enough memory.
pub(super) fn append_nal(out: &mut Vec<u8>, kind: NalType, reference: u8, payload: &[u8]) -> Option<()> {
    // There is at most one more byte for two bytes.
    out.try_reserve(5 + payload.len() + payload.len() / 2).ok()?;
    out.extend_from_slice(&[0, 0, 0, 1, (reference << 5) | kind as u8]);
    let mut done = 0;
    let mut zeros = 0;
    let mut index = 0;
    while index < payload.len() {
        let byte = payload[index];
        if zeros == 2 && byte <= 3 {
            out.extend_from_slice(&payload[done..index]);
            out.push(3);
            done = index;
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        index += 1;
    }
    out.extend_from_slice(&payload[done..]);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_exp_golomb_codes() {
        let mut writer = BitWriter::default();
        for value in [0, 1, 2, 7, 255, 256, 70_000] {
            let before = writer.position();
            writer.ue(value);
            assert_eq!(writer.position() - before, ue_size(value) as i32);
        }
        writer.clear();
        writer.ue(0);
        writer.se(1);
        writer.se(-1);
        writer.ue(3);
        writer.trailing_bits();
        assert_eq!(writer.as_bytes(), &[0b1010_0110, 0b0100_1000]);
    }

    #[test]
    fn goes_back_to_a_mark() {
        let mut writer = BitWriter::default();
        writer.write(30, 5);
        let mark = writer.mark();
        writer.write(32, u32::MAX);
        writer.rewind(mark);
        writer.write(2, 1);
        writer.flush();
        assert_eq!(writer.as_bytes(), &21u32.to_be_bytes());
    }

    #[test]
    fn prevents_false_start_codes() {
        let mut out = Vec::new();
        append_nal(&mut out, NalType::Sps, 3, &[0, 0, 0, 0, 0, 1, 0, 0, 4, 0, 0, 3]).expect("enough memory");
        assert_eq!(out, [0, 0, 0, 1, 0x67, 0, 0, 3, 0, 0, 3, 0, 1, 0, 0, 4, 0, 0, 3, 3]);
    }
}
