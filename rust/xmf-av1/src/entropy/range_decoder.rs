//! Reads symbols: section 8.2 of the specification.

use super::{split, Cdf};

/// Bits that are read at once.
type Window = u64;

/// Arithmetic decoder of a tile.
///
/// After the end of the data, it reads zeros. Damaged data gives wrong symbols, but no error.
#[derive(Debug, Clone)]
pub struct RangeDecoder<'data> {
    data: &'data [u8],
    /// Position of the next byte to read. It can be after the end of the data.
    next: usize,
    /// `SymbolValue` in the highest bits, then the next bits of the data. All bits are inverted, and the bits that are
    /// not read yet are ones.
    window: Window,
    /// `SymbolRange`, from 32768 to 65535.
    range: u32,
    /// Bits of the window that are read, after the 16 highest ones. Negative when more are needed.
    available: i32,
    is_adaptive: bool,
}

impl<'data> RangeDecoder<'data> {
    /// Starts to read the data of a tile. `is_adaptive` is false when the probabilities stay the same.
    pub fn new(data: &'data [u8], is_adaptive: bool) -> Self {
        let mut decoder = Self {
            data,
            next: 0,
            window: (1 << (Window::BITS - 1)) - 1,
            range: 1 << 15,
            available: -15,
            is_adaptive,
        };
        decoder.refill();
        decoder
    }

    /// Reads a symbol with `symbol_count` values, and adapts its probabilities.
    #[inline(always)]
    pub fn symbol<const LEN: usize>(&mut self, cdf: &mut Cdf<LEN>, symbol_count: usize) -> usize {
        debug_assert!(symbol_count <= LEN);
        let value = (self.window >> (Window::BITS - 16)) as u32;
        if LEN == 4 {
            return self.short_symbol(cdf, symbol_count);
        }
        let mut previous = self.range;
        let mut symbol = 0;
        let mut current = split(self.range, cdf.0[0], symbol_count - 1);
        while value < current {
            previous = current;
            symbol += 1;
            // Nothing comes after the last symbol, so its probability is 0.
            let probability = if symbol < LEN - 1 { cdf.0[symbol] } else { 0 };
            current = split(self.range, probability, symbol_count - 1 - symbol);
        }
        self.consume(current, previous - current);
        if self.is_adaptive {
            cdf.adapt(symbol, symbol_count);
        }
        symbol
    }

    /// [`Self::symbol`] for up to 4 values. It compares with all of them, since a branch would often be wrong.
    #[inline(always)]
    fn short_symbol<const LEN: usize>(&mut self, cdf: &mut Cdf<LEN>, symbol_count: usize) -> usize {
        let value = (self.window >> (Window::BITS - 16)) as u32;
        // The probability of what does not exist is 0.
        let start = |symbol: usize| split(self.range, cdf.0[symbol], (symbol_count - 1).saturating_sub(symbol));
        let starts = [self.range, start(0), start(1), start(2), 0];
        let symbol = starts[1..4]
            .iter()
            .map(|start| usize::from(value < *start))
            .sum::<usize>();
        let symbol = symbol & 3;
        self.consume(starts[symbol + 1], starts[symbol] - starts[symbol + 1]);
        if self.is_adaptive {
            cdf.adapt(symbol, symbol_count);
        }
        symbol
    }

    /// Reads a symbol with two values.
    #[inline(always)]
    pub fn flag(&mut self, cdf: &mut Cdf<2>) -> bool {
        let value = (self.window >> (Window::BITS - 16)) as u32;
        let current = split(self.range, cdf.0[0], 1);
        let is_set = value < current;
        if is_set {
            self.consume(0, current);
        } else {
            self.consume(current, self.range - current);
        }
        if self.is_adaptive {
            cdf.adapt(usize::from(is_set), 2);
        }
        is_set
    }

    /// `read_bool()`: a bit whose values are as likely.
    #[inline(always)]
    pub fn bit(&mut self) -> bool {
        let value = (self.window >> (Window::BITS - 16)) as u32;
        let current = split(self.range, 1 << 14, 1);
        // No branch here, since it would be wrong half of the time.
        let is_set = value < current;
        let mask = u32::from(is_set).wrapping_neg();
        let above = self.range - current;
        self.consume(current & !mask, above ^ ((above ^ current) & mask));
        is_set
    }

    /// `read_literal()`: an integer of `count` bits.
    #[inline(always)]
    pub fn bits(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |value, _| value << 1 | u32::from(self.bit()))
    }

    /// `NS(n)`: an integer below `limit`.
    pub fn below(&mut self, limit: u32) -> u32 {
        let width = limit.ilog2() + 1;
        let short_count = (1 << width) - limit;
        let value = self.bits(width - 1);
        if value < short_count {
            value
        } else {
            (value << 1) - short_count + self.bits(1)
        }
    }

    /// Whether the data ends as it should: with a one after the last symbol, then zeros. If not, it is damaged.
    pub fn has_valid_end(&self) -> bool {
        // The bits of the window belong to the next symbol.
        let position = 8 * self.next - (15 + self.available) as usize;
        let Some((last, rest)) = self.data.get(position / 8..).and_then(<[u8]>::split_first) else {
            return false;
        };
        last << (position % 8) == 0x80 && rest.iter().all(|byte| *byte == 0)
    }

    /// Goes on with a part of the range.
    #[inline(always)]
    fn consume(&mut self, start: u32, size: u32) {
        let shift = size.leading_zeros() - 16;
        self.window -= Window::from(start) << (Window::BITS - 16);
        self.window = ((self.window + 1) << shift).wrapping_sub(1);
        self.range = size << shift;
        self.available -= shift as i32;
        if self.available < 0 {
            self.refill();
        }
    }

    /// Fills the window with whole bytes.
    #[inline(always)]
    fn refill(&mut self) {
        (self.window, self.next, self.available) = refill(self.data, self.window, self.next, self.available);
    }
}

/// Returns the next window, the position of the next byte, and the bits that are available. The decoder itself is not an
/// argument, so that its state can stay in registers.
#[cold]
#[inline(never)]
fn refill(data: &[u8], mut window: Window, mut next: usize, mut available: i32) -> (Window, usize, i32) {
    // Position of the next byte in the window.
    let mut shift = Window::BITS as i32 - 24 - available;
    while shift >= 0 {
        if let Some(byte) = data.get(next) {
            window ^= Window::from(*byte) << shift;
        }
        next += 1;
        shift -= 8;
        available += 8;
    }
    (window, next, available)
}
