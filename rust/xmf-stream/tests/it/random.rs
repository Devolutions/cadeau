//! A small deterministic generator, so that failures can be reproduced from their seed.

pub(crate) struct Random(u64);

impl Random {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Returns a number from 0 to `max`, both included.
    pub(crate) fn up_to(&mut self, max: usize) -> usize {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^= value >> 31;

        let bound = u64::try_from(max).expect("64-bit size") + 1;
        usize::try_from(value % bound).expect("not more than `max`")
    }
}

/// An endless sequence of bytes whose period is not a multiple of the page size.
pub(crate) struct Pattern(usize);

impl Pattern {
    pub(crate) fn new() -> Self {
        Self(0)
    }

    pub(crate) fn peek(&self, len: usize) -> Vec<u8> {
        (self.0..self.0 + len)
            .map(|position| u8::try_from(position % 251).expect("less than 256"))
            .collect()
    }

    pub(crate) fn advance(&mut self, len: usize) {
        self.0 += len;
    }

    pub(crate) fn take(&mut self, len: usize) -> Vec<u8> {
        let bytes = self.peek(len);
        self.advance(len);
        bytes
    }
}
