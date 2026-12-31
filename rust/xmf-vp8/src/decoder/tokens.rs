//! Coefficients of the macroblocks.

use crate::common::context::EdgeContext;
use crate::common::modes::ModeInfo;
use crate::common::quant::{Dequantizer, Steps};
use crate::common::tables::{COEF_BANDS, ZIGZAG};
use crate::decoder::bool_decoder::BoolDecoder;

/// What the inverse transform of a block needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BlockContent {
    #[default]
    Empty,
    /// Only the first coefficient can be non-zero.
    DcOnly,
    Full,
}

/// Dequantized coefficients of a block.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Block {
    pub(crate) coeffs: [i16; 16],
    pub(crate) content: BlockContent,
}

/// Coefficients of a macroblock.
#[derive(Debug, Clone, Default)]
pub(crate) struct Residual {
    pub(crate) y2: Option<Block>,
    pub(crate) y: [Block; 16],
    /// U then V.
    pub(crate) uv: [[Block; 4]; 2],
}

impl Block {
    /// Makes the block empty.
    #[inline]
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Probabilities of a type of block, by band, context and node.
pub(crate) type BlockProbs = [[[u8; 11]; 3]; 8];

/// Reads the coefficients of the macroblocks of a row, from the first one.
pub(crate) struct RowReader<'a, 'data> {
    reader: &'a mut BoolDecoder<'data>,
    probs: &'a [BlockProbs; 4],
    /// By segment.
    dequantizers: &'a [Dequantizer; 4],
    left_context: EdgeContext,
}

impl<'a, 'data> RowReader<'a, 'data> {
    pub(crate) fn new(
        reader: &'a mut BoolDecoder<'data>,
        probs: &'a [BlockProbs; 4],
        dequantizers: &'a [Dequantizer; 4],
    ) -> Self {
        Self {
            reader,
            probs,
            dequantizers,
            left_context: EdgeContext::default(),
        }
    }

    /// Reads the coefficients of a macroblock to `residual`, which must be empty. Returns whether there is at least one.
    #[inline]
    pub(crate) fn read(&mut self, info: &mut ModeInfo, above: &mut EdgeContext, residual: &mut Residual) -> bool {
        let has_y2 = !info.mode.is_4x4();
        if info.skip_coeff {
            above.reset(has_y2);
            self.left_context.reset(has_y2);
            return false;
        }
        if self.reader.is_past_end() {
            return false;
        }
        let dequantizer = &self.dequantizers[usize::from(info.segment_id)];
        let left = &mut self.left_context;
        let has_residual = read_residual(self.reader, self.probs, dequantizer, has_y2, above, left, residual);
        info.skip_coeff = !has_residual;
        has_residual
    }
}

/// Reads the coefficients of a macroblock. Returns whether there is at least one.
///
/// All blocks of `residual` must be empty, except the one of the DC coefficients.
pub(crate) fn read_residual(
    reader: &mut BoolDecoder<'_>,
    probs: &[BlockProbs; 4],
    dequantizer: &Dequantizer,
    has_y2: bool,
    above: &mut EdgeContext,
    left: &mut EdgeContext,
    residual: &mut Residual,
) -> bool {
    let mut has_coeffs = false;
    let mut read = |probs, steps, above: &mut bool, left: &mut bool, first, block: &mut Block| {
        let context = usize::from(*above) + usize::from(*left);
        let is_coded = read_block(reader, probs, steps, context, first, block);
        *above = is_coded;
        *left = is_coded;
        has_coeffs |= is_coded;
    };

    residual.y2 = has_y2.then(|| {
        let mut block = Block::default();
        read(&probs[1], dequantizer.y2, &mut above.y2, &mut left.y2, 0, &mut block);
        block
    });
    let (y_probs, first) = if has_y2 { (&probs[0], 1) } else { (&probs[3], 0) };
    for (i, block) in residual.y.iter_mut().enumerate() {
        read(
            y_probs,
            dequantizer.y1,
            &mut above.y[i % 4],
            &mut left.y[i / 4],
            first,
            block,
        );
    }
    for (p, blocks) in residual.uv.iter_mut().enumerate() {
        let (above, left) = (&mut above.uv[p], &mut left.uv[p]);
        for (i, block) in blocks.iter_mut().enumerate() {
            read(&probs[2], dequantizer.uv, &mut above[i % 2], &mut left[i / 2], 0, block);
        }
    }
    has_coeffs
}

/// Reads the coefficients of a block from the one at `first`. Returns whether there is at least one.
fn read_block(
    shared_reader: &mut BoolDecoder<'_>,
    probs: &BlockProbs,
    steps: Steps,
    context: usize,
    first: usize,
    block: &mut Block,
) -> bool {
    let mut node_probs = &probs[first][context];
    if !shared_reader.read(node_probs[0]) {
        return false;
    }
    // Its fields can stay in registers, which is much faster.
    let mut reader = shared_reader.clone();
    for i in first..16 {
        let next_band = &probs[COEF_BANDS[(i + 1).min(15)]];
        if !reader.read(node_probs[1]) {
            // There is no end of block after a zero.
            node_probs = &next_band[0];
            continue;
        }
        let magnitude = if reader.read(node_probs[2]) {
            let magnitude = read_magnitude(&mut reader, node_probs);
            node_probs = &next_band[2];
            magnitude
        } else {
            node_probs = &next_band[1];
            1
        };
        let value = reader.read_sign_of(magnitude);
        let step = if i == 0 { steps.dc } else { steps.ac };
        block.coeffs[ZIGZAG[i]] = value.wrapping_mul(step);
        block.content = if i == 0 {
            BlockContent::DcOnly
        } else {
            BlockContent::Full
        };
        if i == 15 || !reader.read(node_probs[0]) {
            *shared_reader = reader;
            return true;
        }
    }
    // The block ends with zeros.
    block.content = BlockContent::Full;
    *shared_reader = reader;
    true
}

/// Reads the magnitude of a coefficient that is at least 2.
#[inline]
fn read_magnitude(reader: &mut BoolDecoder<'_>, probs: &[u8; 11]) -> i16 {
    // Ranges of magnitudes: the first one, and the probabilities of the bits that follow.
    const LARGE: [(i16, &[u8]); 4] = [
        (11, &[173, 148, 140]),
        (19, &[176, 155, 140, 135]),
        (35, &[180, 157, 141, 134, 130]),
        (67, &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]),
    ];

    if !reader.read(probs[3]) {
        if !reader.read(probs[4]) {
            2
        } else {
            3 + i16::from(reader.read(probs[5]))
        }
    } else if !reader.read(probs[6]) {
        if !reader.read(probs[7]) {
            5 + i16::from(reader.read(159))
        } else {
            7 + 2 * i16::from(reader.read(165)) + i16::from(reader.read(145))
        }
    } else {
        let high = usize::from(reader.read(probs[8]));
        let low = usize::from(reader.read(probs[9 + high]));
        let (first, bit_probs) = LARGE[2 * high + low];
        let extra = bit_probs
            .iter()
            .fold(0, |bits, &prob| bits << 1 | i16::from(reader.read(prob)));
        first + extra
    }
}
