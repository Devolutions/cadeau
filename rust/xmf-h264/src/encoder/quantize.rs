//! Transform and quantization of the residuals.

use bytemuck::{cast, cast_ref};
use wide::{i16x8, i8x16, u16x8, CmpEq};
use xmf_vp9_avx2::Avx2;

use super::quantize_avx2::{CodeChroma, CodeLuma};
use super::residual::{Chroma, Luma, QUARTERS};
use crate::common::lanes::{join_first, join_last, load, load_rows, swap_4x4_pair, widen_first};
#[cfg(target_feature = "simd128")]
use crate::common::simd128;
use crate::common::tables::DEQUANTIZATION_4X4;

/// Coefficients of a 4x4 block.
pub(super) type Block = [i16; 16];
/// Coefficients of an 8x8 block: four 4x4 blocks in the order of the stream.
pub(super) type FourBlocks = [Block; 4];

/// Difference between the rows of [`ROUNDING`] for the same quantizer.
const INTRA: usize = 6;

/// What is added to the coefficients before the division. The rows from [`INTRA`] are for intra macroblocks.
const ROUNDING: [[i16; 3]; 58] = [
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
const FACTORS: [[i16; 3]; 52] = [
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
    /// The largest absolute values that become 0.
    zero_limits: i16x8,
}

/// The fields of [`Quantizer`] by quantizer of the macroblock, for inter and then for intra macroblocks.
static QUANTIZERS: [[[[i16; 8]; 3]; 52]; 2] = [quantizers(0), quantizers(INTRA)];

const fn quantizers(first_rounding: usize) -> [[[i16; 8]; 3]; 52] {
    let mut quantizers = [[[0; 8]; 3]; 52];
    let mut qp = 0;
    while qp < 52 {
        let mut i = 0;
        while i < 8 {
            let column = [0, 1, 0, 1, 1, 2, 1, 2][i];
            let (rounding, factor) = (ROUNDING[qp + first_rounding][column], FACTORS[qp][column]);
            // The largest value with `(value + rounding) * factor < 1 << 16`.
            let zero_limit = (0xFFFF / factor as i32) as i16 - rounding;
            quantizers[qp][0][i] = rounding;
            quantizers[qp][1][i] = factor;
            quantizers[qp][2][i] = zero_limit;
            i += 1;
        }
        qp += 1;
    }
    quantizers
}

impl Quantizer {
    #[inline]
    pub(super) fn new(qp: u8, intra: bool) -> Self {
        let [rounding, factors, zero_limits] = &QUANTIZERS[usize::from(intra)][usize::from(qp)];
        Quantizer {
            rounding: cast(*rounding),
            factors: cast(*factors),
            zero_limits: cast(*zero_limits),
        }
    }

    /// Whether [`block`](Self::block) would make only zeros of four blocks.
    #[inline]
    pub(super) fn makes_zeros(self, blocks: &FourBlocks) -> bool {
        let limit: u16x8 = cast(self.zero_limits);
        let rows: [u16x8; 8] = cast(*blocks);
        let mut above = u16x8::ZERO;
        for row in rows {
            // The values from `-limit` to `limit` become the first ones.
            above |= (row + limit).saturating_sub(limit + limit);
        }
        cast::<u16x8, u128>(above) == 0
    }

    #[inline(always)]
    pub(super) fn rounding(&self) -> &[i16; 8] {
        self.rounding.as_array_ref()
    }

    #[inline(always)]
    pub(super) fn factors(&self) -> &[i16; 8] {
        self.factors.as_array_ref()
    }

    /// The quantizer of the DC coefficients that had another transform.
    #[inline]
    fn of_dc(self) -> (i16, i16) {
        (
            self.rounding.as_array_ref()[0] << 1,
            self.factors.as_array_ref()[0] >> 1,
        )
    }

    /// Transform and quantization of the DC coefficients of the blocks of a chroma plane.
    #[inline]
    pub(super) fn chroma_dc(self, [a, b, c, d]: [i16; 4]) -> [i16; 4] {
        let quantizer = self.of_dc();
        let (s0, s1, s2, s3) = (a + c, a - c, b + d, b - d);
        [s0 + s2, s0 - s2, s1 + s3, s1 - s3].map(|value| quantize_dc(value, quantizer))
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
    let source = load_rows::<8, 8>(source, stride);
    let prediction = load_rows::<8, 8>(prediction, prediction_stride);
    let half = |start: usize| {
        let row = |y: usize| widen_first(source[start + y]) - widen_first(prediction[start + y]);
        let [a, b, c, d] = transform_pair([row(0), row(1), row(2), row(3)]);
        [[join_first(a, b), join_first(c, d)], [join_last(a, b), join_last(c, d)]]
    };
    let ([a, b], [c, d]) = (half(0), half(4));
    [cast(a), cast(b), cast(c), cast(d)]
}

/// Transform of the difference between two blocks of 4x4 samples.
#[inline]
pub(super) fn transform_4x4(source: &[u8], stride: usize, prediction: &[[u8; 4]; 4]) -> Block {
    let [a, b, c, d] = transform_pair(std::array::from_fn(|y| {
        widen_first(load::<4>(&source[y * stride..])) - widen_first(load::<4>(&prediction[y]))
    }));
    cast([join_first(a, b), join_first(c, d)])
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
#[inline(always)]
pub(super) fn scan(block: &Block) -> Block {
    #[cfg(target_feature = "sse2")]
    let levels = scan_vectors(*block);
    #[cfg(target_feature = "simd128")]
    let levels = simd128::scan(*block);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let levels = scan_values(block);
    levels
}

#[cfg(any(test, not(any(target_feature = "sse2", target_feature = "simd128"))))]
#[inline(always)]
fn scan_values(block: &Block) -> Block {
    crate::common::tables::ZIGZAG_4X4.map(|i| block[usize::from(i & 15)])
}

#[cfg(target_feature = "sse2")]
#[inline(always)]
fn scan_vectors(block: Block) -> Block {
    use safe_arch::{
        extract_i16_as_i32_m128i as extract, insert_i16_from_i32_m128i as insert, shuffle_ai_f32_all_m128i as dwords,
        shuffle_ai_i16_h64all_m128i as last_words, shuffle_ai_i16_l64all_m128i as first_words,
    };
    // The order is 0 1 4 8 5 2 3 6, then 9 12 13 10 7 11 14 15. So only 7 and 8 change of half.
    let [first, last]: [safe_arch::m128i; 2] = cast(block);
    let (seven, eight) = (extract::<7>(first), extract::<0>(last));
    // 0 1 2 3 4 8 5 6, then 0 1 4 8 2 3 5 6.
    let first = last_words::<0b10_01_11_00>(insert::<7>(first, eight));
    let first = last_words::<0b11_01_00_10>(dwords::<0b11_01_10_00>(first));
    // 9 10 7 11 12 13 14 15, then 9 10 12 13 7 11 14 15.
    let last = first_words::<0b11_00_10_01>(insert::<0>(last, seven));
    let last = first_words::<0b01_11_10_00>(dwords::<0b11_01_10_00>(last));
    cast([first, last])
}

/// The coefficients after the first one, in the order of the stream.
#[inline(always)]
pub(super) fn scan_ac(block: &Block) -> Block {
    let levels = scan(block);
    #[cfg(target_feature = "sse2")]
    let levels = {
        use safe_arch::{byte_shl_imm_u128_m128i as later, byte_shr_imm_u128_m128i as sooner};
        let [first, last]: [safe_arch::m128i; 2] = cast(levels);
        cast([sooner::<2>(first) | later::<14>(last), sooner::<2>(last)])
    };
    #[cfg(target_feature = "simd128")]
    let levels = simd128::without_first(levels);
    #[cfg(not(any(target_feature = "sse2", target_feature = "simd128")))]
    let levels = std::array::from_fn(|i| if i < 15 { levels[i + 1] } else { 0 });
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

/// How much a block with only ones is worth: little when the ones are far from each other. `mask` is the one of
/// [`nonzero_mask`].
#[inline]
pub(super) fn weight(mut mask: u32) -> i32 {
    const WEIGHTS: [u8; 16] = [3, 2, 2, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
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

/// Which levels of four blocks are not zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Nonzero {
    /// The [`nonzero_mask`] of each block.
    pub(super) masks: [u32; 4],
    /// Whether a block has levels above 1.
    pub(super) large: [bool; 4],
}

/// Transform and quantization of the difference between two luma blocks. `blocks` receives the levels in raster order.
///
/// With `only_small`, this can stop at the first level above 1.
#[inline]
pub(super) fn code_luma(
    source: &Luma,
    prediction: &Luma,
    quantizer: Quantizer,
    only_small: bool,
    blocks: &mut [FourBlocks; 4],
    levels: &mut [Block; 16],
) -> [Nonzero; 4] {
    if let Some(avx2) = Avx2::detect() {
        return avx2.run(CodeLuma {
            source,
            prediction,
            quantizer,
            only_small,
            blocks,
            levels,
        });
    }
    code_luma_without_avx2(source, prediction, quantizer, only_small, blocks, levels)
}

fn code_luma_without_avx2(
    source: &Luma,
    prediction: &Luma,
    quantizer: Quantizer,
    only_small: bool,
    blocks: &mut [FourBlocks; 4],
    levels: &mut [Block; 16],
) -> [Nonzero; 4] {
    let mut found = [Nonzero::default(); 4];
    for (i, (at, levels)) in QUARTERS.into_iter().zip(levels.chunks_exact_mut(4)).enumerate() {
        blocks[i] = transform_8x8(&source[at..], 16, &prediction[at..], 16);
        found[i] = quantize_four(&mut blocks[i], levels, quantizer, scan);
        if only_small && found[i].large != [false; 4] {
            break;
        }
    }
    found
}

/// Transform and quantization of the difference between two chroma blocks. `dc` receives the DC levels, `levels` the others,
/// and `blocks` the same ones in raster order.
#[inline]
pub(super) fn code_chroma(
    source: &Chroma,
    prediction: &Chroma,
    quantizer: Quantizer,
    dc: &mut [[i16; 4]; 2],
    blocks: &mut [FourBlocks; 2],
    levels: &mut [[Block; 4]; 2],
) -> [Nonzero; 2] {
    if let Some(avx2) = Avx2::detect() {
        return avx2.run(CodeChroma {
            source,
            prediction,
            quantizer,
            dc,
            blocks,
            levels,
        });
    }
    code_chroma_without_avx2(source, prediction, quantizer, dc, blocks, levels)
}

fn code_chroma_without_avx2(
    source: &Chroma,
    prediction: &Chroma,
    quantizer: Quantizer,
    dc: &mut [[i16; 4]; 2],
    blocks: &mut [FourBlocks; 2],
    levels: &mut [[Block; 4]; 2],
) -> [Nonzero; 2] {
    [0, 1].map(|plane| {
        let blocks = &mut blocks[plane];
        *blocks = transform_8x8(&source[64 * plane..], 8, &prediction[64 * plane..], 8);
        dc[plane] = quantizer.chroma_dc([0, 1, 2, 3].map(|i| std::mem::take(&mut blocks[i][0])));
        quantize_four(blocks, &mut levels[plane], quantizer, scan_ac)
    })
}

#[inline(always)]
fn quantize_four(
    blocks: &mut FourBlocks,
    levels: &mut [Block],
    quantizer: Quantizer,
    scan: impl Fn(&Block) -> Block,
) -> Nonzero {
    let mut found = Nonzero::default();
    if quantizer.makes_zeros(blocks) {
        *blocks = [[0; 16]; 4];
        levels.fill([0; 16]);
        return found;
    }
    for (i, (block, levels)) in blocks.iter_mut().zip(levels).enumerate() {
        let largest = quantizer.block(block);
        if largest == 0 {
            *levels = [0; 16];
            continue;
        }
        *levels = scan(block);
        found.masks[i] = nonzero_mask(levels);
        found.large[i] = largest > 1;
    }
    found
}

/// The four blocks as one array.
#[inline(always)]
pub(super) fn flat(blocks: &FourBlocks) -> &[i16; 64] {
    cast_ref(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::test_samples;

    #[test]
    fn scans_in_the_order_of_the_stream() {
        let block = std::array::from_fn(|i| 1000 * i as i16 - 7000);
        let levels = scan_values(&block);
        assert_eq!(scan(&block), levels);
        let ac = scan_ac(&block);
        assert_eq!((&ac[..15], ac[15]), (&levels[1..], 0));
    }

    #[test]
    fn weights_depend_on_the_runs() {
        let mut levels = [0; 16];
        let weight = |levels: &Block| weight(nonzero_mask(levels));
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

    #[test]
    fn all_the_processors_give_the_same_levels() {
        for (samples, qp) in (0..=51).flat_map(|qp| test_samples(512 + 52).map(|samples| (samples, qp))) {
            for (intra, shift) in [(false, 0), (false, 2), (true, 3), (false, 4), (true, 5), (false, 6)] {
                let quantizer = Quantizer::new(qp, intra);
                let source: &Luma = samples[usize::from(qp)..][..256]
                    .try_into()
                    .expect("it has this length");
                // The differences are smaller and smaller.
                let prediction: Luma = std::array::from_fn(|i| {
                    let difference = (i32::from(samples[i + 256]) - 128) >> shift;
                    (i32::from(source[i]) + difference).clamp(0, 255) as u8
                });
                let luma = [code_luma, code_luma_without_avx2].map(|code| {
                    let (mut blocks, mut levels) = ([[[7; 16]; 4]; 4], [[7; 16]; 16]);
                    let found = code(source, &prediction, quantizer, false, &mut blocks, &mut levels);
                    let stopped = code(
                        source,
                        &prediction,
                        quantizer,
                        true,
                        &mut [[[0; 16]; 4]; 4],
                        &mut [[0; 16]; 16],
                    );
                    let is_small = |found: [Nonzero; 4]| found.iter().all(|found| found.large == [false; 4]);
                    assert_eq!(is_small(found), is_small(stopped));
                    assert!(!is_small(found) || found == stopped);
                    (found, blocks, levels)
                });
                assert_eq!(luma[0], luma[1], "{qp}, {intra}, {shift}");

                let source = source[..128].try_into().expect("it has this length");
                let prediction = prediction[..128].try_into().expect("it has this length");
                let chroma = [code_chroma, code_chroma_without_avx2].map(|code| {
                    let (mut dc, mut blocks, mut levels) = ([[7; 4]; 2], [[[7; 16]; 4]; 2], [[[7; 16]; 4]; 2]);
                    let found = code(source, prediction, quantizer, &mut dc, &mut blocks, &mut levels);
                    (found, dc, blocks, levels)
                });
                assert_eq!(chroma[0], chroma[1], "{qp}, {intra}, {shift}");
            }
        }
    }

    #[test]
    fn finds_the_blocks_that_become_zeros() {
        for qp in 0..=51 {
            for intra in [false, true] {
                let quantizer = Quantizer::new(qp, intra);
                for i in 0..64 {
                    let blocks_with = |value: i16| {
                        let mut blocks = FourBlocks::default();
                        blocks[i / 16][i % 16] = value;
                        blocks
                    };
                    let largest = |value| {
                        let mut block = Block::default();
                        block[i % 16] = value;
                        quantizer.block(&mut block)
                    };
                    // The smallest value that does not become zero.
                    let first = (1..i16::MAX)
                        .find(|&value| largest(value) != 0)
                        .expect("not always zero");
                    for (sample, is_zero) in [(first - 1, true), (first, false), (i16::MAX, false)] {
                        assert_eq!(
                            quantizer.makes_zeros(&blocks_with(sample)),
                            is_zero,
                            "{qp}, {i}, {sample}"
                        );
                        assert_eq!(
                            quantizer.makes_zeros(&blocks_with(-sample)),
                            is_zero,
                            "{qp}, {i}, -{sample}"
                        );
                    }
                }
            }
        }
    }
}
