//! Tables that belong to no other module.

/// Position in a 4x4 block, by index in the zigzag scan.
pub static ZIGZAG_4X4: [u8; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// Position in an 8x8 block, by index in the zigzag scan.
#[rustfmt::skip]
pub static ZIGZAG_8X8: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5,
    12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Position of a 4x4 block in a macroblock, in raster order, by its index in the stream. This is its own inverse.
pub static BLOCK_TO_RASTER: [u8; 16] = [0, 1, 4, 5, 2, 3, 6, 7, 8, 9, 12, 13, 10, 11, 14, 15];

/// Quantizer of the chroma, by the one of the luma after adding the offset of the picture parameters.
#[rustfmt::skip]
pub static CHROMA_QP: [u8; 52] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
    29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39, 39, 39,
];

/// Factors of the coefficients of a 4x4 block with a quantizer of 0 to 5, without scaling lists: for the positions where
/// the row and the column are even, for those where one of them is, and for the others.
const DEQUANTIZATION_4X4_BASE: [[u16; 3]; 6] = [
    [10, 13, 16],
    [11, 14, 18],
    [13, 16, 20],
    [14, 18, 23],
    [16, 20, 25],
    [18, 23, 29],
];

/// Factors of the coefficients in the first two rows of a 4x4 block, by quantizer. The last two rows have the same ones.
///
/// A coefficient of the transform is the level multiplied by its factor, if there is no scaling list.
pub static DEQUANTIZATION_4X4: [[u16; 8]; 52] = {
    let mut factors = [[0; 8]; 52];
    let mut i = 0;
    while i < 52 * 8 {
        let (qp, position) = (i / 8, i % 8);
        let kind = position / 4 + position % 2;
        factors[qp][position] = DEQUANTIZATION_4X4_BASE[qp % 6][kind] << (qp / 6);
        i += 1;
    }
    factors
};

/// Factors of the coefficients of an 8x8 block with a quantizer of 0 to 5, by [`kind_of_8x8`].
const DEQUANTIZATION_8X8_BASE: [[u8; 6]; 6] = [
    [20, 18, 32, 19, 25, 24],
    [22, 19, 35, 21, 28, 26],
    [26, 23, 42, 24, 33, 31],
    [28, 25, 45, 26, 35, 33],
    [32, 28, 51, 30, 40, 38],
    [36, 32, 58, 34, 46, 43],
];

const fn kind_of_8x8(position: usize) -> usize {
    let (y, x) = (position / 8, position % 8);
    match (y % 4, x % 4) {
        (0, 0) => 0,
        (1 | 3, 1 | 3) => 1,
        (2, 2) => 2,
        (0, 1 | 3) | (1 | 3, 0) => 3,
        (0, 2) | (2, 0) => 4,
        _ => 5,
    }
}

/// Factors of the coefficients of an 8x8 block, by quantizer modulo 6. They still have to be multiplied by the scaling
/// list, and by `2^(qp / 6 - 6)`.
pub static DEQUANTIZATION_8X8: [[u8; 64]; 6] = {
    let mut factors = [[0; 64]; 6];
    let mut i = 0;
    while i < 6 * 64 {
        factors[i / 64][i % 64] = DEQUANTIZATION_8X8_BASE[i / 64][kind_of_8x8(i % 64)];
        i += 1;
    }
    factors
};

/// Limit of the difference across an edge that is filtered, by quantizer with the offset of the slice.
#[rustfmt::skip]
pub static ALPHA: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 5, 6, 7, 8, 9, 10, 12, 13,
    15, 17, 20, 22, 25, 28, 32, 36, 40, 45, 50, 56, 63, 71, 80, 90, 101, 113, 127, 144, 162, 182, 203, 226, 255, 255,
];

/// Limit of the differences on each side of an edge that is filtered, by quantizer with the offset of the slice.
#[rustfmt::skip]
pub static BETA: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4,
    6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 18, 18,
];

/// Largest change of a sample along an edge, by quantizer with the offset of the slice, and by boundary strength.
///
/// It is -1 for a strength of 0: the edge is not filtered. The strength is at most 3 here.
#[rustfmt::skip]
pub static TC0: [[i8; 4]; 52] = [
    [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0],
    [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0],
    [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 0], [-1, 0, 0, 1],
    [-1, 0, 0, 1], [-1, 0, 0, 1], [-1, 0, 0, 1], [-1, 0, 1, 1], [-1, 0, 1, 1], [-1, 1, 1, 1],
    [-1, 1, 1, 1], [-1, 1, 1, 1], [-1, 1, 1, 1], [-1, 1, 1, 2], [-1, 1, 1, 2], [-1, 1, 1, 2],
    [-1, 1, 1, 2], [-1, 1, 2, 3], [-1, 1, 2, 3], [-1, 2, 2, 3], [-1, 2, 2, 4], [-1, 2, 3, 4],
    [-1, 2, 3, 4], [-1, 3, 3, 5], [-1, 3, 4, 6], [-1, 3, 4, 6], [-1, 4, 5, 7], [-1, 4, 5, 8],
    [-1, 4, 6, 9], [-1, 5, 7, 10], [-1, 6, 8, 11], [-1, 6, 8, 13], [-1, 7, 10, 14], [-1, 8, 11, 16],
    [-1, 9, 12, 18], [-1, 10, 13, 20], [-1, 11, 15, 23], [-1, 13, 17, 25],
];

/// Coded block pattern by `codeNum`, for macroblocks with intra 4x4 or 8x8 prediction. Bits 4 and 5 are for the chroma.
#[rustfmt::skip]
pub static INTRA_CODED_BLOCK_PATTERNS: [u8; 48] = [
    47, 31, 15, 0, 23, 27, 29, 30, 7, 11, 13, 14, 39, 43, 45, 46, 16, 3, 5, 10, 12, 19, 21, 26,
    28, 35, 37, 42, 44, 1, 2, 4, 8, 17, 18, 20, 24, 6, 9, 22, 25, 32, 33, 34, 36, 40, 38, 41,
];

/// The same for macroblocks with inter prediction.
#[rustfmt::skip]
pub static INTER_CODED_BLOCK_PATTERNS: [u8; 48] = [
    0, 16, 1, 2, 4, 8, 32, 3, 5, 10, 12, 15, 47, 7, 11, 13, 14, 6, 9, 31, 35, 37, 42, 44,
    33, 34, 36, 40, 39, 43, 45, 46, 17, 18, 20, 24, 19, 21, 26, 28, 23, 27, 29, 30, 22, 25, 38, 41,
];

/// The same as the two tables above for 4:0:0 and 4:4:4, where the pattern has nothing for the chroma.
pub static INTRA_LUMA_PATTERNS: [u8; 16] = [15, 0, 7, 11, 13, 14, 3, 5, 10, 12, 1, 2, 4, 8, 6, 9];
pub static INTER_LUMA_PATTERNS: [u8; 16] = [0, 1, 2, 4, 8, 3, 5, 10, 12, 15, 7, 11, 13, 14, 6, 9];

/// Inverse of [`INTRA_CODED_BLOCK_PATTERNS`]: `codeNum` by coded block pattern.
pub static INTRA_CODE_NUMBERS: [u8; 48] = inverse(&INTRA_CODED_BLOCK_PATTERNS);

/// Inverse of [`INTER_CODED_BLOCK_PATTERNS`].
pub static INTER_CODE_NUMBERS: [u8; 48] = inverse(&INTER_CODED_BLOCK_PATTERNS);

const fn inverse(patterns: &[u8; 48]) -> [u8; 48] {
    let mut codes = [0; 48];
    let mut code = 0;
    while code < 48 {
        codes[patterns[code] as usize] = code as u8;
        code += 1;
    }
    codes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_permutation(values: &[u8]) -> bool {
        let mut values = values.to_vec();
        values.sort_unstable();
        values.iter().enumerate().all(|(i, &value)| usize::from(value) == i)
    }

    #[test]
    fn scans_and_codes_are_permutations() {
        for values in [&ZIGZAG_4X4[..], &ZIGZAG_8X8, &BLOCK_TO_RASTER] {
            assert!(is_permutation(values));
        }
        for values in [INTRA_CODED_BLOCK_PATTERNS, INTER_CODED_BLOCK_PATTERNS] {
            assert!(is_permutation(&values));
        }
        for (i, &block) in BLOCK_TO_RASTER.iter().enumerate() {
            assert_eq!(usize::from(BLOCK_TO_RASTER[usize::from(block)]), i);
        }
    }

    #[test]
    fn factors_have_the_symmetry_of_the_transform() {
        assert_eq!(DEQUANTIZATION_4X4[0], [10, 13, 10, 13, 13, 16, 13, 16]);
        assert_eq!(DEQUANTIZATION_4X4[51][5], 23 << 8);
        for factors in &DEQUANTIZATION_8X8 {
            for i in 0..64 {
                assert_eq!(factors[i], factors[i % 8 * 8 + i / 8]);
            }
        }
    }
}
