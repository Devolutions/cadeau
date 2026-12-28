//! Quantizer steps.

use crate::common::tables::{AC_QUANT, DC_QUANT};

/// Largest quantizer index.
pub(crate) const MAX_Q: i32 = 127;

/// Offsets that a frame header adds to the quantizer index of some coefficients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct QuantDeltas {
    pub(crate) y1_dc: i32,
    pub(crate) y2_dc: i32,
    pub(crate) y2_ac: i32,
    pub(crate) uv_dc: i32,
    pub(crate) uv_ac: i32,
}

/// Quantizer steps of a kind of block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Steps {
    pub(crate) dc: i16,
    pub(crate) ac: i16,
}

/// Quantizer steps of a macroblock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Dequantizer {
    pub(crate) y1: Steps,
    pub(crate) y2: Steps,
    pub(crate) uv: Steps,
}

impl Dequantizer {
    pub(crate) fn new(q_index: i32, deltas: &QuantDeltas) -> Self {
        let step = |table: &[i16; 128], delta: i32| table[(q_index + delta).clamp(0, MAX_Q) as usize];
        Self {
            y1: Steps {
                dc: step(&DC_QUANT, deltas.y1_dc),
                ac: step(&AC_QUANT, 0),
            },
            y2: Steps {
                dc: step(&DC_QUANT, deltas.y2_dc) * 2,
                ac: ((i32::from(step(&AC_QUANT, deltas.y2_ac)) * 101_581) >> 16).max(8) as i16,
            },
            uv: Steps {
                dc: step(&DC_QUANT, deltas.uv_dc).min(132),
                ac: step(&AC_QUANT, deltas.uv_ac),
            },
        }
    }
}
