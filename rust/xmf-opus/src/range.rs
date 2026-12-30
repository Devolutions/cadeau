//! The range coder, shared by SILK and CELT.
//!
//! Symbols are written from the start of the packet, and raw bits from its end.

const SYM_BITS: u32 = 8;
const SYM_MAX: u32 = (1 << SYM_BITS) - 1;
const CODE_BITS: u32 = 32;
const CODE_SHIFT: u32 = CODE_BITS - SYM_BITS - 1;
const CODE_TOP: u32 = 1 << (CODE_BITS - 1);
const CODE_BOT: u32 = CODE_TOP >> SYM_BITS;
const CODE_EXTRA: u32 = (CODE_BITS - 2) % SYM_BITS + 1;
/// Bits of a uniform number that go through the range coder. The others are raw bits.
const UINT_BITS: u32 = 8;
const WINDOW_SIZE: u32 = 32;

/// Fractional bits of [`RangeDecoder::tell_frac`].
pub(crate) const BITRES: i32 = 3;

/// The longest frame, in bytes.
pub(crate) const MAX_FRAME_BYTES: usize = 1275;

/// Number of bits of `value`, 0 for 0.
#[inline]
pub(crate) fn ilog(value: u32) -> i32 {
    (32 - value.leading_zeros()) as i32
}

#[inline]
fn tell_frac(bits_total: i32, range: u32) -> u32 {
    const CORRECTION: [u32; 8] = [35733, 38967, 42495, 46340, 50535, 55109, 60097, 65535];
    let bits = (bits_total << BITRES) as u32;
    let log = ilog(range) as u32;
    let r = range >> (log - 16);
    let mut b = ((r >> 12) - 8) & 7;
    b += u32::from(r > CORRECTION[b as usize]);
    bits.wrapping_sub((log << 3) + b)
}

/// Reads symbols. Data that ends too early is read as zeros.
#[derive(Clone, Debug)]
pub(crate) struct RangeDecoder<'a> {
    data: &'a [u8],
    end_offset: usize,
    end_window: u32,
    end_bits: u32,
    bits_total: i32,
    offset: usize,
    range: u32,
    value: u32,
    scale: u32,
    remainder: u32,
    error: bool,
}

impl<'a> RangeDecoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut decoder = Self {
            data,
            end_offset: 0,
            end_window: 0,
            end_bits: 0,
            bits_total: (CODE_BITS + 1 - (CODE_BITS - CODE_EXTRA) / SYM_BITS * SYM_BITS) as i32,
            offset: 0,
            range: 1 << CODE_EXTRA,
            value: 0,
            scale: 0,
            remainder: 0,
            error: false,
        };
        decoder.remainder = decoder.read_byte();
        decoder.value = decoder.range - 1 - (decoder.remainder >> (SYM_BITS - CODE_EXTRA));
        decoder.normalize();
        decoder
    }

    /// Number of bytes of the frame.
    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    /// Leaves out bytes at the end, which must not have been read yet.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.data = &self.data[..len];
    }

    /// The state at the end of a frame, equal in the encoder and the decoder.
    pub(crate) fn final_range(&self) -> u32 {
        self.range
    }

    /// Whether the data was not valid.
    #[cfg(test)]
    pub(crate) fn has_error(&self) -> bool {
        self.error
    }

    /// Number of bits read, rounded up.
    #[inline]
    pub(crate) fn tell(&self) -> i32 {
        self.bits_total - ilog(self.range)
    }

    /// Number of bits read, in 1/8 of a bit.
    #[inline]
    pub(crate) fn tell_frac(&self) -> u32 {
        tell_frac(self.bits_total, self.range)
    }

    /// Counts all the bits of the frame as read.
    pub(crate) fn skip_to_end(&mut self) {
        self.bits_total += self.data.len() as i32 * 8 - self.tell();
    }

    #[inline]
    fn read_byte(&mut self) -> u32 {
        match self.data.get(self.offset) {
            Some(&byte) => {
                self.offset += 1;
                u32::from(byte)
            }
            None => 0,
        }
    }

    #[inline]
    fn read_byte_from_end(&mut self) -> u32 {
        if self.end_offset < self.data.len() {
            self.end_offset += 1;
            u32::from(self.data[self.data.len() - self.end_offset])
        } else {
            0
        }
    }

    #[inline]
    fn normalize(&mut self) {
        while self.range <= CODE_BOT {
            self.bits_total += SYM_BITS as i32;
            self.range <<= SYM_BITS;
            let previous = self.remainder;
            self.remainder = self.read_byte();
            let symbol = (previous << SYM_BITS | self.remainder) >> (SYM_BITS - CODE_EXTRA);
            self.value = ((self.value << SYM_BITS) + (SYM_MAX & !symbol)) & (CODE_TOP - 1);
        }
    }

    /// Gives the cumulative frequency of the next symbol, below `total`. [`Self::update`] must follow.
    #[inline]
    pub(crate) fn decode(&mut self, total: u32) -> u32 {
        self.scale = self.range / total;
        let s = self.value / self.scale;
        total - (s + 1).min(total)
    }

    /// The same as [`Self::decode`] for a total of `1 << bits`.
    #[inline]
    pub(crate) fn decode_bin(&mut self, bits: u32) -> u32 {
        self.scale = self.range >> bits;
        let s = self.value / self.scale;
        (1 << bits) - (s + 1).min(1 << bits)
    }

    /// Goes past the symbol that has the frequencies from `low` to `high`.
    #[inline]
    pub(crate) fn update(&mut self, low: u32, high: u32, total: u32) {
        let s = self.scale.wrapping_mul(total - high);
        self.value = self.value.wrapping_sub(s);
        self.range = if low > 0 {
            self.scale.wrapping_mul(high - low)
        } else {
            self.range.wrapping_sub(s)
        };
        self.normalize();
    }

    /// Reads a bit that is set with a probability of `1 / (1 << logp)`.
    #[inline]
    pub(crate) fn bit_logp(&mut self, logp: u32) -> bool {
        let s = self.range >> logp;
        let bit = self.value < s;
        if bit {
            self.range = s;
        } else {
            self.value -= s;
            self.range -= s;
        }
        self.normalize();
        bit
    }

    /// Reads a symbol from a table that holds `(1 << bits)` minus the cumulative frequencies, and ends with 0.
    #[inline]
    pub(crate) fn icdf(&mut self, icdf: &[u8], bits: u32) -> usize {
        let r = self.range >> bits;
        let mut s = self.range;
        let mut symbol = 0;
        loop {
            let t = s;
            s = r.wrapping_mul(u32::from(icdf[symbol]));
            if self.value >= s {
                self.value -= s;
                self.range = t - s;
                break;
            }
            symbol += 1;
        }
        self.normalize();
        symbol
    }

    /// Reads a number below `total`, all being equally probable.
    #[inline]
    pub(crate) fn uint(&mut self, total: u32) -> u32 {
        debug_assert!(total > 1);
        let max = total - 1;
        let bits = ilog(max) as u32;
        if bits > UINT_BITS {
            let bits = bits - UINT_BITS;
            let ft = (max >> bits) + 1;
            let s = self.decode(ft);
            self.update(s, s + 1, ft);
            let t = s << bits | self.bits(bits);
            if t <= max {
                return t;
            }
            self.error = true;
            max
        } else {
            let s = self.decode(total);
            self.update(s, s + 1, total);
            s
        }
    }

    /// Reads up to 25 raw bits, from the end of the frame.
    #[inline]
    pub(crate) fn bits(&mut self, bits: u32) -> u32 {
        let mut window = self.end_window;
        let mut available = self.end_bits;
        if available < bits {
            loop {
                window |= self.read_byte_from_end() << available;
                available += SYM_BITS;
                if available > WINDOW_SIZE - SYM_BITS {
                    break;
                }
            }
        }
        let value = window & ((1 << bits) - 1);
        self.end_window = window >> bits;
        self.end_bits = available - bits;
        self.bits_total += bits as i32;
        value
    }
}

/// Everything in a [`RangeEncoder`] but its bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RangeEncoderState {
    len: usize,
    end_offset: usize,
    end_window: u32,
    end_bits: u32,
    bits_total: i32,
    offset: usize,
    range: u32,
    value: u32,
    /// Number of pending bytes that a carry would change.
    pending: u32,
    remainder: Option<u32>,
    error: bool,
}

impl RangeEncoderState {
    /// Number of bytes that were written at the start.
    pub(crate) fn range_bytes(&self) -> usize {
        self.offset
    }
}

/// Writes symbols into a frame of a given length.
#[derive(Clone, Debug)]
pub(crate) struct RangeEncoder {
    data: [u8; MAX_FRAME_BYTES],
    state: RangeEncoderState,
}

impl RangeEncoder {
    /// Starts a frame of `len` bytes, at most [`MAX_FRAME_BYTES`].
    pub(crate) fn new(len: usize) -> Self {
        debug_assert!(len <= MAX_FRAME_BYTES);
        Self {
            data: [0; MAX_FRAME_BYTES],
            state: RangeEncoderState {
                len: len.min(MAX_FRAME_BYTES),
                end_offset: 0,
                end_window: 0,
                end_bits: 0,
                bits_total: CODE_BITS as i32 + 1,
                offset: 0,
                range: CODE_TOP,
                value: 0,
                pending: 0,
                remainder: None,
                error: false,
            },
        }
    }

    /// The bytes of the frame. They are complete after [`Self::finish`].
    pub(crate) fn data(&self) -> &[u8] {
        &self.data[..self.state.len]
    }

    pub(crate) fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data[..self.state.len]
    }

    /// Number of bytes of the frame.
    pub(crate) fn len(&self) -> usize {
        self.state.len
    }

    /// Number of bytes written at the start.
    pub(crate) fn range_bytes(&self) -> usize {
        self.state.offset
    }

    /// The state without the bytes, for [`Self::restore`].
    pub(crate) fn state(&self) -> RangeEncoderState {
        self.state
    }

    /// Goes back to a previous state. The bytes written since then stay, and must be put back too if they matter.
    pub(crate) fn restore(&mut self, state: RangeEncoderState) {
        self.state = state;
    }

    pub(crate) fn final_range(&self) -> u32 {
        self.state.range
    }

    /// Whether the frame was too short.
    #[cfg(test)]
    pub(crate) fn has_error(&self) -> bool {
        self.state.error
    }

    /// Number of bits written, rounded up.
    #[inline]
    pub(crate) fn tell(&self) -> i32 {
        self.state.bits_total - ilog(self.state.range)
    }

    /// Number of bits written, in 1/8 of a bit.
    #[inline]
    pub(crate) fn tell_frac(&self) -> u32 {
        tell_frac(self.state.bits_total, self.state.range)
    }

    /// Counts all the bits of the frame as written.
    pub(crate) fn skip_to_end(&mut self) {
        self.state.bits_total += self.state.len as i32 * 8 - self.tell();
    }

    #[inline]
    fn write_byte(&mut self, value: u32) {
        let state = &mut self.state;
        if state.offset + state.end_offset >= state.len {
            state.error = true;
        } else {
            self.data[state.offset] = value as u8;
            state.offset += 1;
        }
    }

    #[inline]
    fn write_byte_at_end(&mut self, value: u32) {
        let state = &mut self.state;
        if state.offset + state.end_offset >= state.len {
            state.error = true;
        } else {
            state.end_offset += 1;
            self.data[state.len - state.end_offset] = value as u8;
        }
    }

    #[inline]
    fn carry_out(&mut self, symbol: u32) {
        if symbol == SYM_MAX {
            self.state.pending += 1;
            return;
        }
        let carry = symbol >> SYM_BITS;
        if let Some(remainder) = self.state.remainder {
            self.write_byte(remainder + carry);
        }
        while self.state.pending > 0 {
            self.write_byte((SYM_MAX + carry) & SYM_MAX);
            self.state.pending -= 1;
        }
        self.state.remainder = Some(symbol & SYM_MAX);
    }

    #[inline]
    fn normalize(&mut self) {
        while self.state.range <= CODE_BOT {
            self.carry_out(self.state.value >> CODE_SHIFT);
            self.state.value = (self.state.value << SYM_BITS) & (CODE_TOP - 1);
            self.state.range <<= SYM_BITS;
            self.state.bits_total += SYM_BITS as i32;
        }
    }

    #[inline]
    fn encode_scaled(&mut self, r: u32, low: u32, high: u32, total: u32) {
        let state = &mut self.state;
        if low > 0 {
            state.value = state.value.wrapping_add(state.range - r * (total - low));
            state.range = r * (high - low);
        } else {
            state.range -= r * (total - high);
        }
        self.normalize();
    }

    /// Writes the symbol that has the frequencies from `low` to `high`, of `total`.
    #[inline]
    pub(crate) fn encode(&mut self, low: u32, high: u32, total: u32) {
        self.encode_scaled(self.state.range / total, low, high, total);
    }

    /// The same as [`Self::encode`] for a total of `1 << bits`.
    #[inline]
    pub(crate) fn encode_bin(&mut self, low: u32, high: u32, bits: u32) {
        self.encode_scaled(self.state.range >> bits, low, high, 1 << bits);
    }

    /// Writes a bit that is set with a probability of `1 / (1 << logp)`.
    #[inline]
    pub(crate) fn bit_logp(&mut self, bit: bool, logp: u32) {
        let s = self.state.range >> logp;
        let r = self.state.range - s;
        if bit {
            self.state.value = self.state.value.wrapping_add(r);
            self.state.range = s;
        } else {
            self.state.range = r;
        }
        self.normalize();
    }

    /// Writes a symbol of a table as in [`RangeDecoder::icdf`].
    #[inline]
    pub(crate) fn icdf(&mut self, symbol: usize, icdf: &[u8], bits: u32) {
        let r = self.state.range >> bits;
        let state = &mut self.state;
        if symbol > 0 {
            let previous = u32::from(icdf[symbol - 1]);
            state.value = state.value.wrapping_add(state.range - r * previous);
            state.range = r * (previous - u32::from(icdf[symbol]));
        } else {
            state.range -= r * u32::from(icdf[0]);
        }
        self.normalize();
    }

    /// Writes a number below `total`, all being equally probable.
    #[inline]
    pub(crate) fn uint(&mut self, value: u32, total: u32) {
        debug_assert!(total > 1);
        let max = total - 1;
        let bits = ilog(max) as u32;
        if bits > UINT_BITS {
            let bits = bits - UINT_BITS;
            let low = value >> bits;
            self.encode(low, low + 1, (max >> bits) + 1);
            self.bits(value & ((1 << bits) - 1), bits);
        } else {
            self.encode(value, value + 1, total);
        }
    }

    /// Writes up to 25 raw bits, from the end of the frame.
    #[inline]
    pub(crate) fn bits(&mut self, value: u32, bits: u32) {
        let mut window = self.state.end_window;
        let mut used = self.state.end_bits;
        if used + bits > WINDOW_SIZE {
            loop {
                self.write_byte_at_end(window & SYM_MAX);
                window >>= SYM_BITS;
                used -= SYM_BITS;
                if used < SYM_BITS {
                    break;
                }
            }
        }
        window |= value << used;
        self.state.end_window = window;
        self.state.end_bits = used + bits;
        self.state.bits_total += bits as i32;
    }

    /// Changes the first `bits` bits (at most 8), which must have been written with probabilities that are powers of two.
    pub(crate) fn patch_initial_bits(&mut self, value: u32, bits: u32) {
        let shift = SYM_BITS - bits;
        let mask = ((1 << bits) - 1) << shift;
        let state = &mut self.state;
        if state.offset > 0 {
            self.data[0] = (u32::from(self.data[0]) & !mask | value << shift) as u8;
        } else if let Some(remainder) = &mut state.remainder {
            *remainder = *remainder & !mask | value << shift;
        } else if state.range <= CODE_TOP >> bits {
            state.value = state.value & !(mask << CODE_SHIFT) | value << (CODE_SHIFT + shift);
        } else {
            state.error = true;
        }
    }

    /// Makes the frame shorter. What was written must fit.
    pub(crate) fn shrink(&mut self, len: usize) {
        let state = &mut self.state;
        debug_assert!(state.offset + state.end_offset <= len);
        self.data
            .copy_within(state.len - state.end_offset..state.len, len - state.end_offset);
        state.len = len;
    }

    /// Writes what remains, and fills the unused bytes with zeros.
    pub(crate) fn finish(&mut self) {
        let mut bits = CODE_BITS as i32 - ilog(self.state.range);
        let mut mask = (CODE_TOP - 1) >> bits;
        let mut end = self.state.value.wrapping_add(mask) & !mask;
        if end | mask >= self.state.value.wrapping_add(self.state.range) {
            bits += 1;
            mask >>= 1;
            end = self.state.value.wrapping_add(mask) & !mask;
        }
        while bits > 0 {
            self.carry_out(end >> CODE_SHIFT);
            end = (end << SYM_BITS) & (CODE_TOP - 1);
            bits -= SYM_BITS as i32;
        }
        if self.state.remainder.is_some() || self.state.pending > 0 {
            self.carry_out(0);
        }
        let mut window = self.state.end_window;
        let mut used = self.state.end_bits;
        while used >= SYM_BITS {
            self.write_byte_at_end(window & SYM_MAX);
            window >>= SYM_BITS;
            used -= SYM_BITS;
        }
        let state = &mut self.state;
        if state.error {
            return;
        }
        self.data[state.offset..state.len - state.end_offset].fill(0);
        if used > 0 {
            if state.end_offset >= state.len {
                state.error = true;
            } else {
                let free = -bits;
                if state.offset + state.end_offset >= state.len && free < used as i32 {
                    window &= (1 << free) - 1;
                    state.error = true;
                }
                self.data[state.len - state.end_offset - 1] |= window as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbols_come_back() {
        const ICDF: [u8; 4] = [200, 100, 10, 0];
        let mut encoder = RangeEncoder::new(200);
        for i in 0..150u32 {
            encoder.icdf((i % 4) as usize, &ICDF, 8);
            encoder.bit_logp(i % 5 == 0, 3);
            encoder.uint(i * 7 % 1000, 1000);
            encoder.uint(i % 11, 11);
            encoder.bits(i % 8, 3);
            if i >= 45 {
                break;
            }
        }
        let bits = encoder.tell();
        encoder.finish();
        assert!(!encoder.has_error());
        let mut decoder = RangeDecoder::new(encoder.data());
        for i in 0..46u32 {
            assert_eq!(decoder.icdf(&ICDF, 8), (i % 4) as usize);
            assert_eq!(decoder.bit_logp(3), i % 5 == 0);
            assert_eq!(decoder.uint(1000), i * 7 % 1000);
            assert_eq!(decoder.uint(11), i % 11);
            assert_eq!(decoder.bits(3), i % 8);
        }
        assert_eq!(decoder.tell(), bits);
        assert_eq!(decoder.final_range(), encoder.final_range());
        assert!(!decoder.has_error());
    }

    #[test]
    fn a_frame_that_is_too_short_is_an_error() {
        let mut encoder = RangeEncoder::new(4);
        for i in 0..20 {
            encoder.uint(i, 1000);
        }
        encoder.finish();
        assert!(encoder.has_error());
    }

    #[test]
    fn missing_data_is_read_as_zeros() {
        let mut decoder = RangeDecoder::new(&[]);
        for _ in 0..100 {
            assert!(decoder.uint(1000) < 1000);
            decoder.bits(20);
        }
    }
}
