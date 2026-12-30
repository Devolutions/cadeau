//! What the encoder and the decoder of the bands have in common.

use super::vq;
use crate::range::{RangeDecoder, RangeEncoder, RangeEncoderState};

/// How the coefficients of a band are spread over their neighbors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Spread {
    None,
    Light,
    Normal,
    Aggressive,
}

impl Spread {
    pub(super) fn from_symbol(symbol: usize) -> Self {
        match symbol {
            0 => Self::None,
            1 => Self::Light,
            2 => Self::Normal,
            _ => Self::Aggressive,
        }
    }
}

/// Writes or reads the symbols of a frame.
///
/// The methods take the value to write, and return it. A decoder ignores it, and returns the value that it reads.
pub(super) trait Coder {
    /// Whether this is an encoder.
    const ENCODES: bool;
    /// What [`Self::restore`] needs.
    type State: Copy;

    fn tell_frac(&self) -> i32;
    fn bit_logp(&mut self, bit: bool, logp: u32) -> bool;
    fn uint(&mut self, value: u32, total: u32) -> u32;
    fn bits(&mut self, value: u32, bits: u32) -> u32;
    /// A symbol whose frequencies `range` gives. `find` gives the symbol at a frequency.
    fn symbol(
        &mut self,
        symbol: u32,
        total: u32,
        range: impl Fn(u32) -> (u32, u32),
        find: impl FnOnce(u32) -> u32,
    ) -> u32;
    /// Quantizes a part of a band. Returns which short blocks have pulses.
    fn pulses(&mut self, x: &mut [f32], pulses: usize, spread: Spread, blocks: usize, gain: f32, resynth: bool) -> u32;

    fn state(&self) -> Self::State;
    fn restore(&mut self, state: Self::State);
    /// The bytes that may change after a state.
    fn bytes_after(&mut self, state: Self::State) -> &mut [u8];
}

impl Coder for RangeDecoder<'_> {
    const ENCODES: bool = false;
    type State = ();

    #[inline]
    fn tell_frac(&self) -> i32 {
        RangeDecoder::tell_frac(self) as i32
    }

    #[inline]
    fn bit_logp(&mut self, _bit: bool, logp: u32) -> bool {
        RangeDecoder::bit_logp(self, logp)
    }

    #[inline]
    fn uint(&mut self, _value: u32, total: u32) -> u32 {
        RangeDecoder::uint(self, total)
    }

    #[inline]
    fn bits(&mut self, _value: u32, bits: u32) -> u32 {
        RangeDecoder::bits(self, bits)
    }

    #[inline]
    fn symbol(
        &mut self,
        _symbol: u32,
        total: u32,
        range: impl Fn(u32) -> (u32, u32),
        find: impl FnOnce(u32) -> u32,
    ) -> u32 {
        let symbol = find(self.decode(total));
        let (low, high) = range(symbol);
        self.update(low, high, total);
        symbol
    }

    #[inline]
    fn pulses(
        &mut self,
        x: &mut [f32],
        pulses: usize,
        spread: Spread,
        blocks: usize,
        gain: f32,
        _resynth: bool,
    ) -> u32 {
        vq::dequantize(x, pulses, spread, blocks, self, gain)
    }

    fn state(&self) {}

    fn restore(&mut self, _state: ()) {}

    fn bytes_after(&mut self, _state: ()) -> &mut [u8] {
        &mut []
    }
}

impl Coder for RangeEncoder {
    const ENCODES: bool = true;
    type State = RangeEncoderState;

    #[inline]
    fn tell_frac(&self) -> i32 {
        RangeEncoder::tell_frac(self) as i32
    }

    #[inline]
    fn bit_logp(&mut self, bit: bool, logp: u32) -> bool {
        RangeEncoder::bit_logp(self, bit, logp);
        bit
    }

    #[inline]
    fn uint(&mut self, value: u32, total: u32) -> u32 {
        RangeEncoder::uint(self, value, total);
        value
    }

    #[inline]
    fn bits(&mut self, value: u32, bits: u32) -> u32 {
        RangeEncoder::bits(self, value, bits);
        value
    }

    #[inline]
    fn symbol(
        &mut self,
        symbol: u32,
        total: u32,
        range: impl Fn(u32) -> (u32, u32),
        _find: impl FnOnce(u32) -> u32,
    ) -> u32 {
        let (low, high) = range(symbol);
        self.encode(low, high, total);
        symbol
    }

    #[inline]
    fn pulses(&mut self, x: &mut [f32], pulses: usize, spread: Spread, blocks: usize, gain: f32, resynth: bool) -> u32 {
        vq::quantize(x, pulses, spread, blocks, self, gain, resynth)
    }

    fn state(&self) -> RangeEncoderState {
        RangeEncoder::state(self)
    }

    fn restore(&mut self, state: RangeEncoderState) {
        RangeEncoder::restore(self, state);
    }

    fn bytes_after(&mut self, state: RangeEncoderState) -> &mut [u8] {
        let start = state.range_bytes();
        &mut self.data_mut()[start..]
    }
}
