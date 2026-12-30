//! Transform and quantization of the residuals.

use bytemuck::{cast, cast_ref};
use wide::{i16x8, i8x16, CmpEq};

use crate::common::lanes::{load, swap_4x4_pair, widen_first};
use crate::common::tables::{DEQUANTIZATION_4X4, ZIGZAG_4X4};

/// Coefficients of a 4x4 block.
pub(super) type Block = [i16; 16];
/// Coefficients of an 8x8 block: four 4x4 blocks in the order of the stream.
pub(super) type FourBlocks = [Block; 4];

/// Difference between the rows of [`ROUNDING`] for the same quantizer.
const INTRA: usize = 6;

/// What is added to the coefficients before the division. The rows from [`INTRA`] are for intra macroblocks.
static ROUNDING: [[i16; 3]; 58] = [
    [0, 1, 1],
    [0, 1, 1],
    [1, 1, 1],
    [1, 1, 1],
    [1, 1, 2],
    [1, 1, 2],
    [1, 1, 2],
    [1, 1, 2],
    [1, 2, 3],
    [1, 2, 3],
    [1, 2, 3],
    [1, 2, 4],
    [2, 3, 4],
    [2, 3, 5],
    [2, 3, 5],
    [2, 4, 6],
    [3, 4, 7],
    [3, 5, 8],
    [3, 5, 8],
    [4, 6, 9],
    [4, 7, 10],
    [5, 8, 12],
    [5, 8, 13],
    [6, 10, 15],
    [7, 11, 17],
    [7, 12, 19],
    [9, 13, 21],
    [9, 15, 24],
    [11, 17, 26],
    [12, 19, 30],
    [13, 22, 33],
    [15, 23, 38],
    [17, 27, 42],
    [19, 30, 48],
    [21, 33, 52],
    [24, 38, 60],
    [27, 43, 67],
    [29, 47, 75],
    [35, 53, 83],
    [37, 60, 96],
    [43, 67, 104],
    [48, 77, 121],
    [53, 87, 133],
    [59, 93, 150],
    [69, 107, 167],
    [75, 120, 192],
    [85, 133, 208],
    [96, 153, 242],
    [107, 173, 267],
    [117, 187, 300],
    [139, 213, 333],
    [149, 240, 383],
    [171, 267, 417],
    [192, 307, 483],
    [213, 347, 533],
    [235, 373, 600],
    [277, 427, 667],
    [299, 480, 767],
];
/// Inverses of the quantizer steps, with 16 bits after the point.
static FACTORS: [[i16; 3]; 52] = [
    [26214, 16132, 10486],
    [23832, 14980, 9320],
    [20164, 13108, 8388],
    [18724, 11650, 7294],
    [16384, 10486, 6710],
    [14564, 9118, 5786],
    [13107, 8066, 5243],
    [11916, 7490, 4660],
    [10082, 6554, 4194],
    [9362, 5825, 3647],
    [8192, 5243, 3355],
    [7282, 4559, 2893],
    [6554, 4033, 2622],
    [5958, 3745, 2330],
    [5041, 3277, 2097],
    [4681, 2913, 1824],
    [4096, 2622, 1678],
    [3641, 2280, 1447],
    [3277, 2017, 1311],
    [2979, 1873, 1165],
    [2521, 1639, 1049],
    [2341, 1456, 912],
    [2048, 1311, 839],
    [1821, 1140, 723],
    [1638, 1008, 655],
    [1490, 936, 583],
    [1260, 819, 524],
    [1170, 728, 456],
    [1024, 655, 419],
    [910, 570, 362],
    [819, 504, 328],
    [745, 468, 291],
    [630, 410, 262],
    [585, 364, 228],
    [512, 328, 210],
    [455, 285, 181],
    [410, 252, 164],
    [372, 234, 146],
    [315, 205, 131],
    [293, 182, 114],
    [256, 164, 105],
    [228, 142, 90],
    [205, 126, 82],
    [186, 117, 73],
    [158, 102, 66],
    [146, 91, 57],
    [128, 82, 52],
    [114, 71, 45],
    [102, 63, 41],
    [93, 59, 36],
    [79, 51, 33],
    [73, 46, 28],
];

/// How to quantize coefficients.
#[derive(Clone, Copy)]
pub(super) struct Quantizer {
    /// Two rows of a block, whose other rows have the same values.
    rounding: i16x8,
    factors: i16x8,
}

impl Quantizer {
    #[inline]
    pub(super) fn new(qp: u8, intra: bool) -> Self {
        let two_rows = |[a, b, c]: [i16; 3]| i16x8::new([a, b, a, b, b, c, b, c]);
        Quantizer {
            rounding: two_rows(ROUNDING[usize::from(qp) + if intra { INTRA } else { 0 }]),
            factors: two_rows(FACTORS[usize::from(qp)]),
        }
    }

    /// The quantizer of the DC coefficients that had another transform.
    #[inline]
    pub(super) fn of_dc(self) -> (i16, i16) {
        (
            self.rounding.as_array_ref()[0] << 1,
            self.factors.as_array_ref()[0] >> 1,
        )
    }

    /// Quantizes a block, and returns the largest absolute value.
    #[inline]
    pub(super) fn block(self, block: &mut Block) -> i16 {
        let mut largest = i16x8::ZERO;
        let mut rows: [i16x8; 2] = cast(*block);
        for row in &mut rows {
            // The coefficients have less than 15 bits.
            let absolute = i16x8::mul_keep_high(row.abs() + self.rounding, self.factors);
            largest = largest.max(absolute);
            let sign = *row >> 15;
            *row = (absolute ^ sign) - sign;
        }
        *block = cast(rows);
        largest.reduce_max()
    }
}

#[inline]
fn quantize_dc(value: i16, (rounding, factor): (i16, i16)) -> i16 {
    let absolute = ((i32::from(rounding) + i32::from(value).abs()) * i32::from(factor)) >> 16;
    (if value < 0 { -absolute } else { absolute }) as i16
}

/// Transform of the difference between two blocks of 8x8 samples.
#[inline]
pub(super) fn transform_8x8(source: &[u8], stride: usize, prediction: &[u8], prediction_stride: usize) -> FourBlocks {
    let mut blocks = [[0; 16]; 4];
    let source = &source[..7 * stride + 8];
    let prediction = &prediction[..7 * prediction_stride + 8];
    for (half, blocks) in blocks.chunks_exact_mut(2).enumerate() {
        let rows = transform_pair(std::array::from_fn(|y| {
            let y = 4 * half + y;
            widen_first(load::<8>(&source[y * stride..])) - widen_first(load::<8>(&prediction[y * prediction_stride..]))
        }));
        for (y, row) in rows.into_iter().enumerate() {
            let row = row.to_array();
            blocks[0][4 * y..][..4].copy_from_slice(&row[..4]);
            blocks[1][4 * y..][..4].copy_from_slice(&row[4..]);
        }
    }
    blocks
}

/// Transform of the difference between two blocks of 4x4 samples.
#[inline]
pub(super) fn transform_4x4(source: &[u8], stride: usize, prediction: &[[u8; 4]; 4]) -> Block {
    let rows = transform_pair(std::array::from_fn(|y| {
        widen_first(load::<4>(&source[y * stride..])) - widen_first(load::<4>(&prediction[y]))
    }));
    let mut block = [0; 16];
    for (out, row) in block.chunks_exact_mut(4).zip(rows) {
        out.copy_from_slice(&row.as_array_ref()[..4]);
    }
    block
}

/// Transform of two 4x4 blocks next to each other.
#[inline(always)]
fn transform_pair(rows: [i16x8; 4]) -> [i16x8; 4] {
    let transform = |[a, b, c, d]: [i16x8; 4]| {
        let (s0, s3, s1, s2) = (a + d, a - d, b + c, b - c);
        [s0 + s1, s3 + s3 + s2, s0 - s1, s3 - (s2 + s2)]
    };
    // The steps have no rounding, so the order of the directions does not matter.
    swap_4x4_pair(transform(swap_4x4_pair(transform(rows))))
}

/// The coefficients in the order of the stream.
#[inline]
pub(super) fn scan(block: &Block) -> Block {
    ZIGZAG_4X4.map(|i| block[usize::from(i & 15)])
}

/// The coefficients after the first one, in the order of the stream.
#[inline]
pub(super) fn scan_ac(block: &Block) -> Block {
    let mut levels = scan(block);
    levels.copy_within(1.., 0);
    levels[15] = 0;
    levels
}

/// Bit `i` is set when the value `i` is not zero.
#[inline]
pub(super) fn nonzero_mask(levels: &Block) -> u32 {
    let zeros = i8x16::from_i16x16_saturate(cast(*levels)).cmp_eq(i8x16::ZERO);
    !(zeros.move_mask() as u32) & 0xFFFF
}

#[inline]
pub(super) fn nonzero_count(levels: &Block) -> i8 {
    nonzero_mask(levels).count_ones() as i8
}

/// How much a block with only ones is worth: little when the ones are far from each other.
#[inline]
pub(super) fn weight(levels: &Block) -> i32 {
    const WEIGHTS: [u8; 16] = [3, 2, 2, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut mask = nonzero_mask(levels);
    let mut weight = 0;
    let mut previous = -1;
    while mask != 0 {
        let position = mask.trailing_zeros() as i32;
        weight += i32::from(WEIGHTS[(position - previous - 1) as usize & 15]);
        previous = position;
        mask &= mask - 1;
    }
    weight
}

/// Multiplies the levels of a block by the steps of the quantizer.
#[inline]
pub(super) fn dequantize(block: &mut Block, qp: u8) {
    let steps: i16x8 = cast(DEQUANTIZATION_4X4[usize::from(qp)]);
    let rows: [i16x8; 2] = cast(*block);
    *block = cast(rows.map(|row| row * steps));
}

/// Transform of the DC coefficients of the 16 blocks of a macroblock, in raster order, and their quantization.
pub(super) fn quantize_luma_dc(blocks: &[FourBlocks; 4], quantizer: Quantizer) -> Block {
    let mut dc = [0i32; 16];
    for (i, dc) in dc.iter_mut().enumerate() {
        // From the raster order to the one of the stream.
        let (x, y) = (i % 4, i / 4);
        *dc = i32::from(blocks[y / 2 * 2 + x / 2][y % 2 * 2 + x % 2][0]);
    }
    let butterfly = |[a, b, c, d]: [i32; 4]| {
        let (s0, s3, s1, s2) = (a + d, a - d, b + c, b - c);
        [s0 + s1, s3 + s2, s0 - s1, s3 - s2]
    };
    for row in dc.chunks_exact_mut(4) {
        let values = butterfly([row[0], row[1], row[2], row[3]]);
        row.copy_from_slice(&values);
    }
    let mut levels = [0; 16];
    let quantizer = quantizer.of_dc();
    for x in 0..4 {
        for (y, value) in butterfly([dc[x], dc[4 + x], dc[8 + x], dc[12 + x]])
            .into_iter()
            .enumerate()
        {
            let value = ((value + 1) >> 1).clamp(i32::from(i16::MIN), i32::from(i16::MAX));
            levels[4 * y + x] = quantize_dc(value as i16, quantizer);
        }
    }
    levels
}

/// Transform of the DC coefficients of a chroma plane.
#[inline]
fn chroma_dc(blocks: &FourBlocks) -> [i16; 4] {
    let [a, b, c, d] = [blocks[0][0], blocks[1][0], blocks[2][0], blocks[3][0]];
    let (s0, s1, s2, s3) = (a + c, a - c, b + d, b - d);
    [s0 + s2, s0 - s2, s1 + s3, s1 - s3]
}

/// Transform and quantization of the DC coefficients of a chroma plane, which become zeros in the blocks.
#[inline]
pub(super) fn quantize_chroma_dc(blocks: &mut FourBlocks, quantizer: Quantizer) -> [i16; 4] {
    let dc = chroma_dc(blocks);
    for block in blocks {
        block[0] = 0;
    }
    let quantizer = quantizer.of_dc();
    dc.map(|value| quantize_dc(value, quantizer))
}

/// Whether a DC coefficient of a chroma plane does not become zero.
#[inline]
pub(super) fn has_chroma_dc(blocks: &FourBlocks, quantizer: Quantizer) -> bool {
    let (rounding, factor) = quantizer.of_dc();
    let threshold = (i32::from(u16::MAX) / i32::from(factor) - i32::from(rounding)) as i16;
    chroma_dc(blocks)
        .iter()
        .any(|value| i32::from(*value).abs() > i32::from(threshold))
}

/// The four blocks as one array.
#[inline(always)]
pub(super) fn flat(blocks: &FourBlocks) -> &[i16; 64] {
    cast_ref(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_depend_on_the_runs() {
        let mut levels = [0; 16];
        assert_eq!((weight(&levels), nonzero_count(&levels)), (0, 0));
        levels[0] = 1;
        assert_eq!(weight(&levels), 3);
        levels[2] = -1;
        assert_eq!((weight(&levels), nonzero_count(&levels)), (5, 2));
        levels[15] = 300;
        assert_eq!((weight(&levels), nonzero_mask(&levels)), (5, 0x8005));
    }

    #[test]
    fn quantizes_like_the_formula() {
        for qp in [0, 11, 26, 40, 51u8] {
            for intra in [false, true] {
                let quantizer = Quantizer::new(qp, intra);
                let mut block: Block = std::array::from_fn(|i| (i as i16 * 619 - 4500) / (1 + i as i16 % 5 * 7));
                let expected = std::array::from_fn(|i| {
                    let column = [0, 1, 0, 1, 1, 2, 1, 2][i % 8];
                    let rounding = ROUNDING[usize::from(qp) + if intra { 6 } else { 0 }][column];
                    quantize_dc(block[i], (rounding, FACTORS[usize::from(qp)][column]))
                });
                let largest = quantizer.block(&mut block);
                assert_eq!(block, expected);
                assert_eq!(
                    i32::from(largest),
                    expected.iter().map(|x| i32::from(*x).abs()).max().expect("not empty")
                );
            }
        }
    }
}
