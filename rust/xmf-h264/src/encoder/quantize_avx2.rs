//! The transform and the quantization of `quantize` with vectors of 32 bytes.
//!
//! Four blocks of 4x4 are done together: two next to each other in each half of the vectors.

use bytemuck::{cast, cast_ref};
use xmf_vp9_avx2::{Avx2, I16x16, U8x32, Work};

use super::quantize::{Block, FourBlocks, Nonzero, Quantizer};
use super::residual::{Chroma, Luma};
use crate::common::lanes_avx2::{join_columns, sixteen, swap_4x4};

/// For each half of the levels, the positions of the values in the same half of the block, and in the other one.
type Order = [[u8; 32]; 2];

/// Shuffles that give the values at `positions` of a block.
const fn order(positions: [u8; 16]) -> Order {
    let mut order = [[255; 32]; 2];
    let mut i = 0;
    while i < 16 {
        let position = positions[i];
        if position < 16 {
            let in_other_half = (position as usize / 8 != i / 8) as usize;
            order[in_other_half][2 * i] = position % 8 * 2;
            order[in_other_half][2 * i + 1] = position % 8 * 2 + 1;
        }
        i += 1;
    }
    order
}

/// The order of `scan`.
static SCAN: Order = order([0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15]);
/// The order of `scan_ac`.
static SCAN_AC: Order = order([1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15, 255]);

/// `code_luma` of `quantize`.
pub(super) struct CodeLuma<'a> {
    pub(super) source: &'a Luma,
    pub(super) prediction: &'a Luma,
    pub(super) quantizer: Quantizer,
    pub(super) only_small: bool,
    pub(super) blocks: &'a mut [FourBlocks; 4],
    pub(super) levels: &'a mut [Block; 16],
}

impl Work for CodeLuma<'_> {
    type Output = [Nonzero; 4];

    #[inline(always)]
    fn run(self, avx2: Avx2) -> [Nonzero; 4] {
        let steps = Steps::new(avx2, self.quantizer, &SCAN);
        let mut found = [Nonzero::default(); 4];
        // Four rows at a time. They have two blocks of two quarters of the macroblock.
        for i in 0..4 {
            let mut rows = [avx2.splat_i16(0); 4];
            for (y, row) in rows.iter_mut().enumerate() {
                let at = 64 * i + 16 * y;
                *row =
                    avx2.load_16(sixteen(self.source, at)).widen() - avx2.load_16(sixteen(self.prediction, at)).widen();
            }
            let (quarter, first) = (i / 2 * 2, i % 2 * 2);
            let four = steps.code(transform(rows));
            for (j, (quarter, block)) in [
                (quarter, first),
                (quarter, first + 1),
                (quarter + 1, first),
                (quarter + 1, first + 1),
            ]
            .into_iter()
            .enumerate()
            {
                self.blocks[quarter][block] = four.blocks[j].to_array();
                self.levels[4 * quarter + block] = cast(four.levels[j].to_array());
                found[quarter].masks[block] = four.masks[j];
                found[quarter].large[block] = four.large[j];
            }
            if self.only_small && four.large != [false; 4] {
                break;
            }
        }
        found
    }
}

/// `code_chroma` of `quantize`.
pub(super) struct CodeChroma<'a> {
    pub(super) source: &'a Chroma,
    pub(super) prediction: &'a Chroma,
    pub(super) quantizer: Quantizer,
    pub(super) dc: &'a mut [[i16; 4]; 2],
    pub(super) blocks: &'a mut [FourBlocks; 2],
    pub(super) levels: &'a mut [[Block; 4]; 2],
}

impl Work for CodeChroma<'_> {
    type Output = [Nonzero; 2];

    #[inline(always)]
    fn run(self, avx2: Avx2) -> [Nonzero; 2] {
        let steps = Steps::new(avx2, self.quantizer, &SCAN_AC);
        let without_first = avx2.from_i16(cast([[0i16, -1, -1, -1]; 4])).to_bytes();
        let mut found = [Nonzero::default(); 2];
        for (plane, found) in found.iter_mut().enumerate() {
            // Two rows in each vector.
            let mut pairs = [avx2.splat_i16(0); 4];
            for (i, pair) in pairs.iter_mut().enumerate() {
                let at = 64 * plane + 16 * i;
                *pair =
                    avx2.load_16(sixteen(self.source, at)).widen() - avx2.load_16(sixteen(self.prediction, at)).widen();
            }
            // The blocks above are in the first halves, and those below in the last ones.
            let [a, b, c, d] = pairs;
            let rows = [a.first_halves(c), a.last_halves(c), b.first_halves(d), b.last_halves(d)];
            let mut columns = transform(rows);
            let first = columns[0].to_array();
            self.dc[plane] = self.quantizer.chroma_dc([first[0], first[4], first[8], first[12]]);
            columns[0] = (columns[0].to_bytes() & without_first).to_words();

            let four = steps.code(columns);
            for i in 0..4 {
                self.blocks[plane][i] = four.blocks[i].to_array();
                self.levels[plane][i] = cast(four.levels[i].to_array());
            }
            *found = Nonzero {
                masks: four.masks,
                large: four.large,
            };
        }
        found
    }
}

/// How to quantize and to order the coefficients.
struct Steps {
    /// For the even columns, and for the odd ones.
    rounding: [I16x16; 2],
    factors: [I16x16; 2],
    order: [U8x32; 2],
}

/// Four quantized blocks: those of the first halves, and then of the last ones.
struct Four {
    /// In raster order.
    blocks: [I16x16; 4],
    levels: [U8x32; 4],
    masks: [u32; 4],
    large: [bool; 4],
}

impl Steps {
    #[inline(always)]
    fn new(avx2: Avx2, quantizer: Quantizer, order: &Order) -> Self {
        // The values are the same for the rows as for the columns.
        let [rounding, factors]: [&[u64; 2]; 2] = [cast_ref(quantizer.rounding()), cast_ref(quantizer.factors())];
        let four_times = [rounding[0], rounding[1], factors[0], factors[1]].map(
            #[inline(always)]
            |values| avx2.from_u64([values; 4]).to_words(),
        );
        Steps {
            rounding: [four_times[0], four_times[1]],
            factors: [four_times[2], four_times[3]],
            order: [avx2.load(&order[0]), avx2.load(&order[1])],
        }
    }

    /// Quantizes the columns of four blocks.
    #[inline(always)]
    fn code(&self, columns: [I16x16; 4]) -> Four {
        let mut values = columns;
        for (i, value) in values.iter_mut().enumerate() {
            // The coefficients have less than 15 bits.
            *value = (value.absolute() + self.rounding[i % 2]).times_high(self.factors[i % 2]);
        }
        let [a, b, c, d] = values;
        let any = a.to_bytes() | b.to_bytes() | c.to_bytes() | d.to_bytes();
        if any.is_zero() {
            // All the values are zeros.
            return Four {
                blocks: [a; 4],
                levels: [any; 4],
                masks: [0; 4],
                large: [false; 4],
            };
        }
        for (value, column) in values.iter_mut().zip(columns) {
            *value = value.with_sign_of(column);
        }
        let [a, b, c, d] = swap_4x4(values);
        let blocks = [a.first_halves(b), c.first_halves(d), a.last_halves(b), c.last_halves(d)];
        let mut levels = [any; 4];
        for (levels, block) in levels.iter_mut().zip(blocks) {
            let bytes = block.to_bytes();
            *levels = bytes.shuffle(self.order[0]) | bytes.last_and_first(bytes).shuffle(self.order[1]);
        }
        let [a, b, c, d] = levels;
        let (first, last) = (nonzero_masks(a, b), nonzero_masks(c, d));
        Four {
            blocks,
            levels,
            masks: [first.0[0], first.0[1], last.0[0], last.0[1]],
            large: [first.1[0], first.1[1], last.1[0], last.1[1]],
        }
    }
}

/// `nonzero_mask` for two blocks, and whether they have levels above 1.
#[inline(always)]
fn nonzero_masks(a: U8x32, b: U8x32) -> ([u32; 2], [bool; 2]) {
    let bytes = a.to_words().narrow_signed(b.to_words());
    let zeros = bytes.zeros();
    let ones = zeros - zeros.equals(zeros);
    let nonzero = !bytes.equals(zeros).high_bits();
    // From -1 to 1, the sum is at most 2.
    let large = !(bytes + ones).saturating_sub(ones + ones).equals(zeros).high_bits();
    (split(nonzero), split(large).map(|mask| mask != 0))
}

/// The bits of two blocks. `mask` has eight bits of each one, then the other ones.
#[inline(always)]
fn split(mask: u32) -> [u32; 2] {
    [mask & 0xFF | mask >> 8 & 0xFF00, mask >> 8 & 0xFF | mask >> 16 & 0xFF00]
}

/// The transform, without swapping back the rows and the columns.
#[inline(always)]
fn transform(rows: [I16x16; 4]) -> [I16x16; 4] {
    butterflies(join_columns(swap_4x4(butterflies(rows))))
}

#[inline(always)]
fn butterflies([a, b, c, d]: [I16x16; 4]) -> [I16x16; 4] {
    let (s0, s3, s1, s2) = (a + d, a - d, b + c, b - c);
    [s0 + s1, s3 + s3 + s2, s0 - s1, s3 - (s2 + s2)]
}
