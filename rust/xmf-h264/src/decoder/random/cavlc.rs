use super::bits::Bits;
use super::choices::Choices;
use super::Writer;
use crate::common::cavlc::{
    CHROMA_DC, CHROMA_DC_TOTAL_ZEROS, COEFF_TOKENS, RUNS_BEFORE, TALL_CHROMA_DC_TOKENS, TALL_CHROMA_DC_TOTAL_ZEROS,
    TOTAL_ZEROS,
};
use crate::common::tables::{
    INTER_CODED_BLOCK_PATTERNS, INTER_LUMA_PATTERNS, INTRA_CODED_BLOCK_PATTERNS, INTRA_LUMA_PATTERNS,
};
use crate::decoder::cavlc::Cavlc;
use crate::decoder::syntax::{BlockKind, Syntax};
use crate::error::Result;

/// Writes random macroblocks with variable-length codes.
#[derive(Debug, Clone)]
pub struct CavlcWriter {
    pub bits: Bits,
    pub choices: Choices,
    /// Number of skipped macroblocks that are not written yet.
    pub skipped: u32,
}

impl CavlcWriter {
    fn unsigned(&mut self, value: u32) -> u32 {
        self.bits.unsigned(value);
        value
    }

    fn code(&mut self, (code, len): (u8, u8)) {
        assert_ne!(len, 0, "the code exists");
        self.bits.put(code.into(), len.into());
    }

    /// Writes levels from the highest frequency. The first ones are ones, without anything else than their sign.
    fn levels(&mut self, levels: &[i32], ones: usize) {
        for &level in &levels[..ones] {
            self.bits.flag(level < 0);
        }
        let mut suffix_len = u32::from(levels.len() > 10 && ones < 3);
        for (i, &level) in levels.iter().enumerate().skip(ones) {
            let mut code = 2 * level.unsigned_abs() - 2 + u32::from(level < 0);
            if i == ones && ones < 3 {
                code -= 2;
            }
            if suffix_len == 0 && code < 14 {
                self.bits.put(1, code + 1);
            } else if suffix_len == 0 && code < 30 {
                self.bits.put(1, 15);
                self.bits.put(code - 14, 4);
            } else if suffix_len > 0 && code < 15 << suffix_len {
                self.bits.put(1, (code >> suffix_len) + 1);
                self.bits.put(code & ((1 << suffix_len) - 1), suffix_len);
            } else {
                self.bits.put(1, 16);
                let rest = code - (15 << suffix_len) - if suffix_len == 0 { 15 } else { 0 };
                assert!(rest < 4096, "the level is small");
                self.bits.put(rest, 12);
            }
            suffix_len = suffix_len.max(1);
            if level.unsigned_abs() > 3 << (suffix_len - 1) && suffix_len < 6 {
                suffix_len += 1;
            }
        }
    }
}

impl Writer for CavlcWriter {
    fn choices(&mut self) -> &mut Choices {
        &mut self.choices
    }

    fn end_macroblock(&mut self, is_last: bool) {
        if is_last {
            if self.skipped > 0 {
                self.bits.unsigned(self.skipped);
            }
            self.bits.end();
        }
    }

    fn into_bits(self) -> Bits {
        self.bits
    }
}

impl Syntax for CavlcWriter {
    const IS_CABAC: bool = false;

    fn is_skipped(&mut self, _is_b: bool, _context: impl FnOnce() -> usize) -> bool {
        let is_skipped = self.choices.is_skipped();
        if is_skipped {
            self.skipped += 1;
        } else {
            self.bits.unsigned(self.skipped);
            self.skipped = 0;
        }
        is_skipped
    }

    fn has_more(&mut self, _was_skipped: bool) -> bool {
        unreachable!("the writer decides")
    }

    fn i_type(&mut self, _context: usize) -> u32 {
        let kind = self.choices.intra_type();
        self.unsigned(kind)
    }

    fn p_type(&mut self) -> u32 {
        let kind = self.choices.inter_type(5).unwrap_or_else(|kind| 5 + kind);
        self.unsigned(kind)
    }

    fn b_type(&mut self, _context: usize) -> u32 {
        let kind = self.choices.inter_type(23).unwrap_or_else(|kind| 23 + kind);
        self.unsigned(kind)
    }

    fn p_sub_type(&mut self) -> u32 {
        let kind = self.choices.random.below(4);
        self.unsigned(kind)
    }

    fn b_sub_type(&mut self) -> u32 {
        let kind = self.choices.random.below(13);
        self.unsigned(kind)
    }

    fn has_transform_8x8(&mut self, _context: usize) -> bool {
        let value = self.choices.random.chance(50);
        self.bits.flag(value);
        value
    }

    fn intra_mode(&mut self) -> Option<u8> {
        let mode = self.choices.intra_mode();
        self.bits.flag(mode.is_none());
        if let Some(mode) = mode {
            self.bits.put(mode.into(), 3);
        }
        mode
    }

    fn chroma_mode(&mut self, _context: usize) -> u32 {
        let mode = self.choices.random.below(4);
        self.unsigned(mode)
    }

    fn coded_block_pattern(&mut self, is_intra: bool, _near: [u8; 2], has_chroma: bool) -> u32 {
        let pattern = self.choices.pattern(has_chroma);
        let patterns: &[u8] = match (is_intra, has_chroma) {
            (true, true) => &INTRA_CODED_BLOCK_PATTERNS,
            (false, true) => &INTER_CODED_BLOCK_PATTERNS,
            (true, false) => &INTRA_LUMA_PATTERNS,
            (false, false) => &INTER_LUMA_PATTERNS,
        };
        let code = patterns.iter().position(|&other| u32::from(other) == pattern);
        self.bits.unsigned(code.expect("the pattern exists") as u32);
        pattern
    }

    fn qp_difference(&mut self, _context: usize) -> i32 {
        let difference = self.choices.qp_difference();
        self.bits.signed(difference);
        difference
    }

    fn reference(&mut self, _context: usize, count: u32) -> u32 {
        let reference = self.choices.random.below(count);
        if count == 2 {
            self.bits.flag(reference == 0);
        } else {
            self.bits.unsigned(reference);
        }
        reference
    }

    fn vector_difference(&mut self, _sums: [u16; 2]) -> [i16; 2] {
        let difference = self.choices.vector_difference();
        for difference in difference {
            self.bits.signed(difference.into());
        }
        difference
    }

    fn block_context(counts: [u8; 2], is_intra: bool) -> usize {
        <Cavlc<'_> as Syntax>::block_context(counts, is_intra)
    }

    fn block(
        &mut self,
        kind: BlockKind,
        plane: usize,
        context: usize,
        len: usize,
        mut place: impl FnMut(usize, i32),
    ) -> Result<u8> {
        let coefficients = self.choices.coefficients(kind, plane, len, true);
        let count = coefficients.len();
        let ones = coefficients
            .iter()
            .rev()
            .take(3)
            .take_while(|(_, level)| level.abs() == 1);
        let ones = ones.count();
        let is_chroma_dc = kind == BlockKind::ChromaDc;
        let is_tall = is_chroma_dc && len == 8;
        self.code(if is_tall {
            TALL_CHROMA_DC_TOKENS[count][ones]
        } else {
            COEFF_TOKENS[if is_chroma_dc { CHROMA_DC } else { context }][count][ones]
        });
        let levels: Vec<i32> = coefficients.iter().rev().map(|&(_, level)| level).collect();
        self.levels(&levels, ones);
        if let Some(&(last, _)) = coefficients.last() {
            let mut zeros = last + 1 - count;
            if count < len {
                self.code(if is_tall {
                    TALL_CHROMA_DC_TOTAL_ZEROS[count][zeros]
                } else if is_chroma_dc {
                    CHROMA_DC_TOTAL_ZEROS[count][zeros]
                } else {
                    TOTAL_ZEROS[count][zeros]
                });
            }
            for pair in coefficients.windows(2).rev() {
                if zeros > 0 {
                    let run = pair[1].0 - pair[0].0 - 1;
                    self.code(RUNS_BEFORE[zeros.min(7)][run]);
                    zeros -= run;
                }
            }
        }
        for (position, level) in coefficients {
            place(position, level);
        }
        Ok(count as u8)
    }

    fn samples(&mut self, depths: [u8; 2], out: &mut [u16]) -> Result<()> {
        self.bits.align(false);
        for (i, sample) in out.iter_mut().enumerate() {
            let depth = u32::from(depths[usize::from(i >= 256)]);
            *sample = self.choices.random.below(1 << depth) as u16;
            self.bits.put((*sample).into(), depth);
        }
        Ok(())
    }

    fn check(&self) -> Result<()> {
        Ok(())
    }
}
