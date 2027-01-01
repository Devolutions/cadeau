//! Writing of the macroblocks with the variable-length codes.

use super::bits::BitWriter;
use super::macroblock::{quantizer_change, Cache, Macroblock, MbKind, Mv, POSITIONS};
use super::quantize::{nonzero_mask, Block};
use super::residual::Levels;
use crate::common::cavlc::{
    coeff_token_context, CHROMA_DC, CHROMA_DC_TOTAL_ZEROS, COEFF_TOKENS, RUNS_BEFORE, TOTAL_ZEROS,
};
use crate::common::tables::{BLOCK_TO_RASTER, INTER_CODE_NUMBERS, INTRA_CODE_NUMBERS};

/// A level that has no code. A larger quantizer can solve both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Overflow;

/// How the macroblock is predicted.
#[derive(Debug, Clone, Default)]
pub(super) struct Prediction {
    /// Mode of an Intra 16x16 macroblock.
    pub(super) mode_16x16: u8,
    /// For the blocks of an Intra 4x4 macroblock, the difference with the predicted mode: `None` if it is the same.
    pub(super) modes_4x4: [Option<u8>; 16],
    /// Predicted vectors of the partitions of an inter macroblock.
    pub(super) mvs: [Mv; 4],
}

/// Positions of the first 4x4 blocks of the partitions, in raster order.
pub(super) fn partitions(kind: MbKind) -> &'static [usize] {
    match kind {
        MbKind::Inter16x16 => &[0],
        MbKind::Inter16x8 => &[0, 8],
        MbKind::Inter8x16 => &[0, 2],
        MbKind::Inter8x8 => &[0, 2, 8, 10],
        _ => &[],
    }
}

/// Writes a macroblock that is not skipped. `last_qp` is the quantizer of the previous one.
pub(super) fn write_macroblock(
    bits: &mut BitWriter,
    mb: &mut Macroblock,
    cache: &Cache,
    prediction: &Prediction,
    levels: &Levels,
    last_qp: &mut u8,
    inter_slice: bool,
    several_references: bool,
) -> Result<(), Overflow> {
    write_prediction(bits, mb, prediction, inter_slice, several_references);
    match mb.kind {
        MbKind::Intra16x16 => {}
        MbKind::Intra4x4 => bits.ue(INTRA_CODE_NUMBERS[usize::from(mb.coded)].into()),
        _ => bits.ue(INTER_CODE_NUMBERS[usize::from(mb.coded)].into()),
    }
    if mb.coded > 0 || mb.kind == MbKind::Intra16x16 {
        bits.se(quantizer_change(*last_qp, mb.qp));
        *last_qp = mb.qp;
        write_residual(bits, mb, cache, levels)
    } else {
        mb.set_qp(*last_qp);
        Ok(())
    }
}

fn write_prediction(
    bits: &mut BitWriter,
    mb: &Macroblock,
    prediction: &Prediction,
    inter_slice: bool,
    several_references: bool,
) {
    let first_intra = if inter_slice { 5 } else { 0 };
    match mb.kind {
        MbKind::Intra4x4 => {
            bits.ue(first_intra);
            for mode in prediction.modes_4x4 {
                match mode {
                    None => bits.flag(true),
                    Some(mode) => bits.write(4, mode.into()),
                }
            }
            bits.ue(mb.chroma_mode.into());
        }
        MbKind::Intra16x16 => {
            let luma = if mb.coded & 15 == 0 { 0 } else { 12 };
            let kind = u32::from(prediction.mode_16x16) + u32::from(mb.coded >> 4 << 2) + luma;
            bits.ue(1 + first_intra + kind);
            bits.ue(mb.chroma_mode.into());
        }
        _ => {
            let partitions = partitions(mb.kind);
            match mb.kind {
                MbKind::Inter16x16 => bits.ue(0),
                MbKind::Inter16x8 => bits.ue(1),
                MbKind::Inter8x16 => bits.ue(2),
                _ => {
                    // The type for four 8x8 blocks that use the first reference, and are not divided.
                    bits.ue(4);
                    bits.write(4, 0b1111);
                }
            }
            if several_references && mb.kind != MbKind::Inter8x8 {
                // The code for the first reference.
                partitions.iter().for_each(|_| bits.flag(true));
            }
            for (&block, &predicted) in partitions.iter().zip(&prediction.mvs) {
                let difference = mb.mvs[block].minus(predicted);
                bits.se(difference.x.into());
                bits.se(difference.y.into());
            }
        }
    }
}

fn write_residual(bits: &mut BitWriter, mb: &Macroblock, cache: &Cache, levels: &Levels) -> Result<(), Overflow> {
    let context = |position: usize| coeff_token_context(cache.average_count(position));
    let is_16x16 = mb.kind == MbKind::Intra16x16;
    if is_16x16 {
        let context = context(POSITIONS[0].into());
        write_block::<16>(bits, &levels.luma_dc, nonzero_mask(&levels.luma_dc), context)?;
    }
    for i in (0..16).filter(|i| mb.coded & (1 << (i / 4)) != 0) {
        let context = context(POSITIONS[i].into());
        let block = &levels.luma[i];
        let mask = if mb.counts[usize::from(BLOCK_TO_RASTER[i])] > 0 {
            nonzero_mask(block)
        } else {
            0
        };
        if is_16x16 {
            write_block::<15>(bits, block, mask, context)?;
        } else {
            write_block::<16>(bits, block, mask, context)?;
        }
    }
    if mb.coded >> 4 != 0 {
        for dc in levels.chroma_dc {
            let mut block = [0; 16];
            block[..4].copy_from_slice(&dc);
            write_block::<4>(bits, &block, nonzero_mask(&block), CHROMA_DC)?;
        }
    }
    if mb.coded >> 4 == 2 {
        for (i, block) in levels.chroma.iter().flatten().enumerate() {
            let position = usize::from(POSITIONS[16 + i]);
            let mask = if cache.counts[position] > 0 {
                nonzero_mask(block)
            } else {
                0
            };
            write_block::<15>(bits, block, mask, context(position))?;
        }
    }
    Ok(())
}

/// Writes the levels of a block of `LEN` coefficients. `mask` has the positions of those that are not zero.
fn write_block<const LEN: usize>(
    bits: &mut BitWriter,
    block: &Block,
    mask: u32,
    context: usize,
) -> Result<(), Overflow> {
    let total = mask.count_ones() as usize;
    if total == 0 {
        let (code, len) = COEFF_TOKENS[context][0][0];
        bits.write(len.into(), code.into());
        return Ok(());
    }

    // The levels and the zeros before them, from the last one.
    let mut levels = [0i32; 16];
    let mut runs = [0u8; 16];
    let mut rest = mask;
    let last = 31 - mask.leading_zeros();
    for (level, run) in levels.iter_mut().zip(&mut runs).take(total) {
        let position = 31 - rest.leading_zeros();
        *level = block[position as usize & 15].into();
        rest ^= 1 << position;
        // For the first coefficient, this is not used.
        *run = (position + rest.leading_zeros()).wrapping_sub(32) as u8;
    }

    let mut ones = 0;
    let mut signs = 0;
    while ones < total.min(3) && levels[ones].abs() == 1 {
        signs = signs << 1 | u32::from(levels[ones] < 0);
        ones += 1;
    }
    let (code, len) = COEFF_TOKENS[context][total][ones];
    bits.write(u32::from(len) + ones as u32, u32::from(code) << ones | signs);

    let mut suffix_len = u32::from(total > 10 && ones < 3);
    for (i, &level) in levels[..total].iter().enumerate().skip(ones) {
        let mut code = 2 * level.unsigned_abs() - if level > 0 { 2 } else { 1 };
        if i == ones && ones < 3 {
            code -= 2;
        }
        write_level(bits, code, suffix_len)?;
        suffix_len = suffix_len.max(1);
        if suffix_len < 6 && level.abs() > 3 << (suffix_len - 1) {
            suffix_len += 1;
        }
    }

    // The rest has at most 9 bits, then 11 for the first run of zeros and 3 for each other.
    let mut codes = 0u64;
    let mut codes_len = 0;
    let mut add = |(code, len): (u8, u8)| {
        codes = codes << len | u64::from(code);
        codes_len += u32::from(len);
    };
    let mut zeros = last as usize + 1 - total;
    if total < LEN {
        add(if LEN == 4 {
            CHROMA_DC_TOTAL_ZEROS[total][zeros]
        } else {
            TOTAL_ZEROS[total][zeros]
        });
    }
    for &run in &runs[..total - 1] {
        if zeros == 0 {
            break;
        }
        add(RUNS_BEFORE[zeros.min(7)][usize::from(run) & 15]);
        zeros -= usize::from(run);
    }
    bits.write_long(codes_len, codes);
    Ok(())
}

/// Writes the code of a level, as a prefix of zeros, a one and a suffix.
#[inline]
fn write_level(bits: &mut BitWriter, code: u32, suffix_len: u32) -> Result<(), Overflow> {
    let prefix = code >> suffix_len;
    let (prefix, suffix, suffix_len) = if (14..30).contains(&prefix) && suffix_len == 0 {
        (14, code - 14, 4)
    } else if prefix >= 15 {
        let suffix = code - (15 << suffix_len);
        if suffix >> 11 != 0 {
            return Err(Overflow);
        }
        (15, if suffix_len == 0 { suffix - 15 } else { suffix }, 12)
    } else {
        (prefix, code - (prefix << suffix_len), suffix_len)
    };
    bits.write(prefix + 1 + suffix_len, 1 << suffix_len | suffix);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written<const LEN: usize>(levels: &[i16], context: usize) -> String {
        let mut block = [0; 16];
        block[..levels.len()].copy_from_slice(levels);
        let mut bits = BitWriter::default();
        write_block::<LEN>(&mut bits, &block, nonzero_mask(&block), context).expect("small levels");
        let len = bits.position() as usize;
        bits.flush();
        let all: Vec<_> = bits.as_bytes().iter().map(|byte| format!("{byte:08b}")).collect();
        let all = all.concat();
        all[..len].to_owned()
    }

    #[test]
    fn writes_known_blocks() {
        // Examples of the literature about CAVLC.
        assert_eq!(
            written::<16>(&[0, 3, 0, 1, -1, -1, 0, 1], 0),
            "000010001110010111101101"
        );
        assert_eq!(
            written::<16>(&[-2, 4, 3, -3, 0, 0, -1], 0),
            "000000011010001001000010111001100"
        );
        assert_eq!(written::<16>(&[], 0), "1");
    }

    #[test]
    fn refuses_levels_that_are_too_large() {
        let mut bits = BitWriter::default();
        let mut block = [0; 16];
        block[0] = 2064;
        assert_eq!(write_block::<16>(&mut bits, &block, 1, 0), Err(Overflow));
        block[0] = 1000;
        assert_eq!(write_block::<16>(&mut bits, &block, 1, 0), Ok(()));
    }
}
