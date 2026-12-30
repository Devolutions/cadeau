//! One description of the syntax for reading and for writing.

use crate::entropy::{Cdf, RangeDecoder, RangeEncoder};

/// Reads or writes the symbols of a tile.
///
/// Each function gets the value to write and returns the value of the stream. A reader ignores what it gets, and a
/// writer returns it. So the functions of this module describe the syntax once: they replace the fields of a block with
/// what these functions return.
pub trait Coder {
    /// Whether the values come from the stream.
    const IS_READER: bool;

    /// A symbol with `symbol_count` values, whose probabilities adapt.
    fn symbol<const LEN: usize>(&mut self, cdf: &mut Cdf<LEN>, symbol_count: usize, value: usize) -> usize;

    /// A symbol with two values.
    fn flag(&mut self, cdf: &mut Cdf<2>, value: bool) -> bool;

    /// A bit whose values are as likely.
    fn bit(&mut self, value: bool) -> bool;

    /// An integer of `count` bits.
    fn bits(&mut self, count: u32, value: u32) -> u32;

    /// An integer below `limit`.
    fn below(&mut self, limit: u32, value: u32) -> u32;

    /// Runs a loop that codes many symbols. A reader can keep its state in registers during this time.
    #[inline(always)]
    fn run<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> R
    where
        Self: Sized,
    {
        work(self)
    }

    /// A symbol that is the position of a value in `all`.
    #[inline(always)]
    fn choice<T: Copy + PartialEq, const LEN: usize>(&mut self, cdf: &mut Cdf<LEN>, all: &[T], value: T) -> T {
        let index = if Self::IS_READER {
            0
        } else {
            all.iter().position(|other| *other == value).unwrap_or_default()
        };
        all[self.symbol(cdf, all.len(), index)]
    }
}

impl Coder for RangeDecoder<'_> {
    const IS_READER: bool = true;

    #[inline(always)]
    fn run<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> R {
        // Nothing else can see this copy.
        let mut decoder = self.clone();
        let result = work(&mut decoder);
        *self = decoder;
        result
    }

    #[inline(always)]
    fn symbol<const LEN: usize>(&mut self, cdf: &mut Cdf<LEN>, symbol_count: usize, _: usize) -> usize {
        self.symbol(cdf, symbol_count)
    }

    #[inline(always)]
    fn flag(&mut self, cdf: &mut Cdf<2>, _: bool) -> bool {
        self.flag(cdf)
    }

    #[inline(always)]
    fn bit(&mut self, _: bool) -> bool {
        self.bit()
    }

    fn bits(&mut self, count: u32, _: u32) -> u32 {
        self.bits(count)
    }

    fn below(&mut self, limit: u32, _: u32) -> u32 {
        self.below(limit)
    }
}

impl Coder for RangeEncoder {
    const IS_READER: bool = false;

    #[inline(always)]
    fn symbol<const LEN: usize>(&mut self, cdf: &mut Cdf<LEN>, symbol_count: usize, value: usize) -> usize {
        self.symbol(cdf, symbol_count, value);
        value
    }

    #[inline(always)]
    fn flag(&mut self, cdf: &mut Cdf<2>, value: bool) -> bool {
        self.flag(cdf, value);
        value
    }

    #[inline(always)]
    fn bit(&mut self, value: bool) -> bool {
        self.bit(value);
        value
    }

    fn bits(&mut self, count: u32, value: u32) -> u32 {
        self.bits(value, count);
        value
    }

    fn below(&mut self, limit: u32, value: u32) -> u32 {
        self.below(value, limit);
        value
    }
}
