//! Coefficients of a transform: `coeffs()` in section 5.11.39 of the specification, and their contexts in section 8.3.2.

use super::Coder;
use crate::entropy::{Cdf, CoefCdfs};
use crate::tables::scan::scan;
use crate::types::{TxClass, TxSize, TxType};

/// Values that `coeff_base` and `coeff_br` can code. The rest comes after the sign.
const LARGEST_CODED_LEVEL: u32 = 14;
/// The longest prefix of the rest of a level.
const MAX_GOLOMB_LEN: u32 = 20;

/// Coefficients of the largest transform.
const MAX_COUNT: usize = 32 * 32;
/// Zeros after each column and after the last one, so that the neighbours always exist.
const PADDING: usize = 4;
const STRIDE_COUNT: usize = 32 + PADDING;

/// Levels that are already known, and that give the contexts of the next ones.
///
/// Each cell has the level up to 15 in its low byte, and the level up to 3 in its high byte. The sum of some cells then
/// has both sums.
#[derive(Debug, Clone)]
pub struct Levels {
    cells: [u16; STRIDE_COUNT * STRIDE_COUNT],
    /// Positions of the coefficients that are not 0. This is only here to use its memory again.
    found: [u16; MAX_COUNT],
}

impl Default for Levels {
    fn default() -> Self {
        Self {
            cells: [0; STRIDE_COUNT * STRIDE_COUNT],
            found: [0; MAX_COUNT],
        }
    }
}

impl Levels {
    #[inline(always)]
    fn cell(level: u32) -> u16 {
        (level.min(3) << 8 | level.min(15)) as u16
    }
}

/// The transform block whose coefficients are coded.
#[derive(Debug, Clone, Copy)]
pub struct CoefBlock {
    pub size: TxSize,
    pub kind: TxType,
    pub is_chroma: bool,
    /// Context of the sign of the first coefficient.
    pub dc_sign_context: usize,
}

/// What the coefficients leave for the contexts of the next blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoefSummary {
    /// Number of coefficients up to the last one that is not 0, in the order of the scan.
    pub count: usize,
    /// `culLevel`: sum of the levels, up to 63.
    pub level_sum: u8,
    /// `dcCategory`: 0, 1 when the first coefficient is negative, and 2 when it is positive.
    pub dc_category: u8,
    /// The highest row that has a coefficient.
    pub last_row: usize,
}

/// `txSzCtx`
pub fn size_context(size: TxSize) -> usize {
    (size.smallest_side() + size.largest_side() + 1) >> 1
}

/// `Coeff_Base_Ctx_Offset`: what the position adds to the context, by the column and the row up to 4.
///
/// For square transforms, for those that are taller than wide, and for the others.
const POSITION_OFFSETS: [[[u8; 5]; 5]; 3] = [
    [
        [0, 1, 6, 6, 21],
        [1, 6, 6, 21, 21],
        [6, 6, 21, 21, 21],
        [6, 21, 21, 21, 21],
        [21, 21, 21, 21, 21],
    ],
    [
        [0, 11, 6, 6, 21],
        [11, 11, 6, 21, 21],
        [11, 11, 21, 21, 21],
        [11, 11, 21, 21, 21],
        [11, 11, 21, 21, 21],
    ],
    [
        [0, 16, 16, 16, 16],
        [16, 16, 16, 16, 16],
        [6, 6, 21, 21, 21],
        [6, 21, 21, 21, 21],
        [21, 21, 21, 21, 21],
    ],
];

/// Shape of the block of coefficients, for the contexts.
#[derive(Clone, Copy)]
struct Shape {
    height_log2: usize,
    stride: usize,
    offsets: &'static [[u8; 5]; 5],
}

impl Shape {
    fn new(size: TxSize) -> Self {
        let height_log2 = size.coded_height_log2();
        Self {
            height_log2,
            stride: (1 << height_log2) + PADDING,
            offsets: &POSITION_OFFSETS[match size.width_log2().cmp(&size.height_log2()) {
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Less => 1,
                std::cmp::Ordering::Greater => 2,
            }],
        }
    }

    /// Column and row of a position.
    #[inline(always)]
    fn split(self, position: usize) -> (usize, usize) {
        (position >> self.height_log2, position & ((1 << self.height_log2) - 1))
    }

    /// Returns the contexts of `coeff_base` and of `coeff_br`.
    #[inline(always)]
    fn contexts(self, class: TxClass, levels: &Levels, position: usize) -> (usize, usize) {
        let (column, row) = self.split(position);
        let cells = &levels.cells[column * self.stride + row..];
        let at = |column: usize, row: usize| usize::from(cells[column * self.stride + row]);
        // `Mag_Ref_Offset_With_Tx_Class`, then the rest of `Sig_Ref_Diff_Offset`.
        let mut close = at(0, 1) + at(1, 0);
        let far;
        let (base_offset, range_offset);
        match class {
            TxClass::TwoDimensions => {
                close += at(1, 1);
                far = at(0, 2) + at(2, 0);
                base_offset = usize::from(self.offsets[column.min(4)][row.min(4)]);
                range_offset = if column < 2 && row < 2 { 7 } else { 14 };
            }
            TxClass::Horizontal => {
                close += at(2, 0);
                far = at(3, 0) + at(4, 0);
                base_offset = 26 + 5 * column.min(2);
                range_offset = if column == 0 { 7 } else { 14 };
            }
            TxClass::Vertical => {
                close += at(0, 2);
                far = at(0, 3) + at(0, 4);
                base_offset = 26 + 5 * row.min(2);
                range_offset = if row == 0 { 7 } else { 14 };
            }
        }
        let base = ((((close + far) >> 8) + 1) >> 1).min(4) + base_offset;
        let range = (((close & 0xFF) + 1) >> 1).min(6);
        if position == 0 {
            // Only the diagonal scan does not have an offset for the first coefficient.
            (if class == TxClass::TwoDimensions { 0 } else { base }, range)
        } else {
            (base, range + range_offset)
        }
    }

    #[inline(always)]
    fn set(self, levels: &mut Levels, position: usize, level: u32) {
        let (column, row) = self.split(position);
        levels.cells[column * self.stride + row] = Levels::cell(level);
    }
}

/// Codes the coefficients of a block that has at least one that is not 0.
///
/// `coefs` are stored one column after the other. A reader puts there what `finish` makes of the position, the level
/// and whether it is negative, for each coefficient that is not 0. The others have to be 0. A writer reads the levels there.
pub fn code<C: Coder>(
    coder: &mut C,
    cdfs: &mut CoefCdfs,
    levels: &mut Levels,
    block: CoefBlock,
    count: usize,
    coefs: &mut [i32],
    finish: impl Fn(usize, u32, bool) -> i32,
) -> CoefSummary {
    // One function for each class, so that the contexts do not have to look at it.
    match block.kind.class() {
        TxClass::TwoDimensions => code_class::<C, 0>(coder, cdfs, levels, block, count, coefs, finish),
        TxClass::Horizontal => code_class::<C, 1>(coder, cdfs, levels, block, count, coefs, finish),
        TxClass::Vertical => code_class::<C, 2>(coder, cdfs, levels, block, count, coefs, finish),
    }
}

#[inline(never)]
fn code_class<C: Coder, const CLASS: u8>(
    coder: &mut C,
    cdfs: &mut CoefCdfs,
    levels: &mut Levels,
    block: CoefBlock,
    count: usize,
    coefs: &mut [i32],
    finish: impl Fn(usize, u32, bool) -> i32,
) -> CoefSummary {
    let class = match CLASS {
        0 => TxClass::TwoDimensions,
        1 => TxClass::Horizontal,
        _ => TxClass::Vertical,
    };
    let size = block.size;
    let shape = Shape::new(size);
    let scan = scan(size, class);
    let coefs = &mut coefs[..scan.len()];
    let context = size_context(size);
    let plane_type = usize::from(block.is_chroma);

    let count = code_count(coder, cdfs, block, count);
    let given = |coefs: &[i32], position: usize| {
        if C::IS_READER {
            0
        } else {
            coefs[position].unsigned_abs()
        }
    };

    let base_cdfs = &mut cdfs.base[context][plane_type];
    let range_cdfs = &mut cdfs.range[context.min(3)][plane_type];
    // From the last coefficient that is not 0 to the first one.
    let mut found_count = 0;

    let last = count - 1;
    for index in (0..count).rev() {
        let position = usize::from(scan[index]);
        let given = given(coefs, position);
        let (base_context, range_context) = shape.contexts(class, levels, position);
        let mut level;
        if index == last {
            let context_of_last = match index {
                0 => 0,
                _ if index <= scan.len() / 8 => 1,
                _ if index <= scan.len() / 4 => 2,
                _ => 3,
            };
            let cdf = &mut cdfs.base_eob[context][plane_type][context_of_last];
            level = 1 + coder.symbol(cdf, 3, given.wrapping_sub(1).min(2) as usize) as u32;
        } else {
            level = coder.symbol(&mut base_cdfs[base_context], 4, given.min(3) as usize) as u32;
        }
        if level > 2 {
            let cdf = &mut range_cdfs[range_context];
            for _ in 0..4 {
                let more = coder.symbol(cdf, 4, given.wrapping_sub(level).min(3) as usize) as u32;
                level += more;
                if more < 3 {
                    break;
                }
            }
        }
        // Zeros are as usual as other levels in dense blocks, so there is no branch for them.
        shape.set(levels, position, level);
        if C::IS_READER {
            coefs[position] = level as i32;
        }
        levels.found[found_count % MAX_COUNT] = position as u16;
        found_count += usize::from(level > 0);
    }

    let mut level_sum = 0u32;
    let mut dc_category = 0;
    let mut last_row = 0;
    let mut last_column = 0;
    for position in levels.found[..found_count].iter().rev() {
        let position = usize::from(*position);
        let given = coefs[position];
        // All scans start with the first coefficient.
        let is_negative = if position == 0 {
            let cdf = &mut cdfs.dc_sign[plane_type][block.dc_sign_context];
            let is_negative = coder.flag(cdf, given < 0);
            dc_category = if is_negative { 1 } else { 2 };
            is_negative
        } else {
            coder.bit(given < 0)
        };
        let mut level = given.unsigned_abs();
        if level > LARGEST_CODED_LEVEL {
            level = LARGEST_CODED_LEVEL + code_golomb(coder, level - LARGEST_CODED_LEVEL);
            level &= 0xF_FFFF;
        }
        level_sum = level_sum.saturating_add(level);
        if C::IS_READER {
            coefs[position] = finish(position, level, is_negative);
        }
        let (column, row) = shape.split(position);
        last_row = last_row.max(row);
        last_column = last_column.max(column);
    }

    // The next block starts with zeros.
    for column in levels.cells.chunks_exact_mut(shape.stride).take(last_column + 1) {
        column[..=last_row].fill(0);
    }

    CoefSummary {
        count,
        level_sum: level_sum.min(63) as u8,
        dc_category,
        last_row,
    }
}

/// Codes the position of the last coefficient that is not 0.
fn code_count<C: Coder>(coder: &mut C, cdfs: &mut CoefCdfs, block: CoefBlock, count: usize) -> usize {
    let size = block.size;
    let plane_type = usize::from(block.is_chroma);
    let area = size.coded_width_log2() + size.coded_height_log2() - 4;
    let has_one_dimension = usize::from(block.kind.class() != TxClass::TwoDimensions);
    // `eobPt - 1`: 0 and 1 are the count minus 1, and each next one is for a range twice as large.
    let given = if count < 2 { 0 } else { (count - 1).ilog2() as usize + 1 };
    let point = coder.symbol(
        &mut cdfs.eob_point[area][plane_type][has_one_dimension],
        area + 5,
        given,
    );
    if point < 2 {
        return point + 1;
    }

    let extra_bits = point as u32 - 1;
    let start = 1 << extra_bits;
    let given = count.wrapping_sub(1 + start) as u32;
    let cdf = &mut cdfs.eob_extra[size_context(size)][plane_type][point - 2];
    let high = coder.flag(cdf, given >> (extra_bits - 1) & 1 == 1);
    let low = coder.bits(extra_bits - 1, given & ((1 << (extra_bits - 1)) - 1));
    1 + start + ((usize::from(high)) << (extra_bits - 1)) + low as usize
}

/// Codes a number from 1: its length with zeros, and then its bits.
#[cold]
fn code_golomb<C: Coder>(coder: &mut C, value: u32) -> u32 {
    let given = if C::IS_READER { 0 } else { value.ilog2() };
    let mut extra_bits = 0;
    while !coder.bit(extra_bits == given) {
        extra_bits += 1;
        if extra_bits == MAX_GOLOMB_LEN {
            // Only damaged data has such levels.
            return 1;
        }
    }
    let low = coder.bits(extra_bits, value & ((1 << extra_bits) - 1));
    1 << extra_bits | low
}

/// Codes whether all coefficients are 0.
pub fn code_all_zero<C: Coder>(
    coder: &mut C,
    cdfs: &mut CoefCdfs,
    size: TxSize,
    context: usize,
    is_all_zero: bool,
) -> bool {
    let cdf: &mut Cdf<2> = &mut cdfs.all_zero[size_context(size)][context];
    coder.flag(cdf, is_all_zero)
}
