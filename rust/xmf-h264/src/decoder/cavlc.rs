use super::bits::BitReader;
use super::syntax::{read_samples, BlockKind, Syntax, NO_BLOCK};
use crate::common::cavlc::{
    coeff_token_context, read_chroma_dc_total_zeros, read_coeff_token, read_run_before, read_tall_chroma_dc_token,
    read_tall_chroma_dc_total_zeros, read_total_zeros, CHROMA_DC,
};
use crate::common::tables::{
    INTER_CODED_BLOCK_PATTERNS, INTER_LUMA_PATTERNS, INTRA_CODED_BLOCK_PATTERNS, INTRA_LUMA_PATTERNS,
};
use crate::error::{corrupt, Result};

/// Reads slices with variable-length codes.
#[derive(Debug)]
pub struct Cavlc<'a> {
    reader: BitReader<'a>,
    /// Number of macroblocks to skip before the next one that is not. `None` if it is not read yet.
    skipped: Option<u32>,
}

impl<'a> Cavlc<'a> {
    pub fn new(reader: BitReader<'a>) -> Self {
        Self { reader, skipped: None }
    }

    /// The levels of a block, from the highest frequency.
    #[inline(always)]
    fn levels(&mut self, count: usize, trailing_ones: usize) -> Result<[i32; 16]> {
        let mut levels = [0; 16];
        let signs = self.reader.peek();
        for (i, level) in levels[..trailing_ones].iter_mut().enumerate() {
            *level = 1 - 2 * ((signs >> (31 - i)) & 1) as i32;
        }
        self.reader.skip(trailing_ones);
        let mut suffix_len = u32::from(count > 10 && trailing_ones < 3);
        for (i, level) in levels[..count].iter_mut().enumerate().skip(trailing_ones) {
            let prefix = self.reader.peek().leading_zeros();
            if prefix > 25 {
                return Err(corrupt("invalid coefficient"));
            }
            self.reader.skip(prefix as usize + 1);
            let mut code = prefix.min(15) << suffix_len;
            let bits = match prefix {
                14 if suffix_len == 0 => 4,
                0..=14 => suffix_len,
                _ => prefix - 3,
            };
            code += self.reader.bits(bits);
            if prefix >= 15 {
                if suffix_len == 0 {
                    code += 15;
                }
                code += (1 << (prefix - 3)) - 4096;
            }
            if i == trailing_ones && trailing_ones < 3 {
                code += 2;
            }
            let size = (code / 2 + 1) as i32;
            *level = if code % 2 == 0 { size } else { -size };
            if suffix_len == 0 {
                suffix_len = 1;
            }
            if size > 3 << (suffix_len - 1) && suffix_len < 6 {
                suffix_len += 1;
            }
        }
        Ok(levels)
    }
}

impl Syntax for Cavlc<'_> {
    const IS_CABAC: bool = false;

    #[inline]
    fn is_skipped(&mut self, _is_b: bool, _context: impl FnOnce() -> usize) -> bool {
        let count = match self.skipped {
            Some(count) => count,
            None => self.reader.unsigned(),
        };
        self.skipped = count.checked_sub(1);
        self.skipped.is_some()
    }

    #[inline]
    fn has_more(&mut self, was_skipped: bool) -> bool {
        (was_skipped && self.skipped != Some(0)) || self.reader.has_more()
    }

    fn i_type(&mut self, _context: usize) -> u32 {
        self.reader.unsigned()
    }

    fn p_type(&mut self) -> u32 {
        self.reader.unsigned()
    }

    fn b_type(&mut self, _context: usize) -> u32 {
        self.reader.unsigned()
    }

    fn p_sub_type(&mut self) -> u32 {
        self.reader.unsigned()
    }

    fn b_sub_type(&mut self) -> u32 {
        self.reader.unsigned()
    }

    fn has_transform_8x8(&mut self, _context: usize) -> bool {
        self.reader.flag()
    }

    #[inline]
    fn intra_mode(&mut self) -> Option<u8> {
        if self.reader.flag() {
            None
        } else {
            Some(self.reader.bits(3) as u8)
        }
    }

    fn chroma_mode(&mut self, _context: usize) -> u32 {
        self.reader.unsigned()
    }

    fn coded_block_pattern(&mut self, is_intra: bool, _near: [u8; 2], has_chroma: bool) -> u32 {
        let patterns: &[u8] = match (is_intra, has_chroma) {
            (true, true) => &INTRA_CODED_BLOCK_PATTERNS,
            (false, true) => &INTER_CODED_BLOCK_PATTERNS,
            (true, false) => &INTRA_LUMA_PATTERNS,
            (false, false) => &INTER_LUMA_PATTERNS,
        };
        // An invalid number stays invalid.
        let code = self.reader.unsigned();
        patterns.get(code as usize).map_or(u32::MAX, |&pattern| pattern.into())
    }

    fn qp_difference(&mut self, _context: usize) -> i32 {
        self.reader.signed()
    }

    #[inline]
    fn reference(&mut self, _context: usize, count: u32) -> u32 {
        if count == 2 {
            u32::from(!self.reader.flag())
        } else {
            self.reader.unsigned()
        }
    }

    #[inline]
    fn vector_difference(&mut self, _sums: [u16; 2]) -> [i16; 2] {
        [self.reader.signed() as i16, self.reader.signed() as i16]
    }

    #[inline(always)]
    fn block_context([left, above]: [u8; 2], _is_intra: bool) -> usize {
        let average = match (left, above) {
            (NO_BLOCK, NO_BLOCK) => 0,
            (count, NO_BLOCK) | (NO_BLOCK, count) => count,
            _ => (left + above + 1) >> 1,
        };
        coeff_token_context(average)
    }

    #[inline]
    fn block(
        &mut self,
        kind: BlockKind,
        _plane: usize,
        context: usize,
        len: usize,
        mut place: impl FnMut(usize, i32),
    ) -> Result<u8> {
        const INVALID: crate::DecodeError = corrupt("invalid coefficients");
        let is_chroma_dc = kind == BlockKind::ChromaDc;
        let is_tall = is_chroma_dc && len == 8;
        let token = if is_tall {
            read_tall_chroma_dc_token(self.reader.peek())
        } else {
            read_coeff_token(self.reader.peek(), if is_chroma_dc { CHROMA_DC } else { context })
        };
        self.reader.skip(usize::from(token.len));
        let count = usize::from(token.coefficients);
        if token.len == 0 || count > len {
            return Err(INVALID);
        }
        if count == 0 {
            return Ok(0);
        }
        let levels = self.levels(count, usize::from(token.trailing_ones))?;
        let mut zeros = 0;
        if count < len {
            let (value, bits) = if is_tall {
                read_tall_chroma_dc_total_zeros(self.reader.peek(), token.coefficients)
            } else if is_chroma_dc {
                read_chroma_dc_total_zeros(self.reader.peek(), token.coefficients)
            } else {
                read_total_zeros(self.reader.peek(), token.coefficients)
            };
            self.reader.skip(usize::from(bits));
            zeros = usize::from(value);
            if bits == 0 || count + zeros > len {
                return Err(INVALID);
            }
        }
        let mut position = count + zeros;
        for (i, &level) in levels[..count].iter().enumerate() {
            // `position` is at least the number of coefficients left plus the zeros between them.
            position -= 1;
            place(position, level);
            if zeros > 0 && i + 1 < count {
                let (run, bits) = read_run_before(self.reader.peek(), zeros as u8);
                self.reader.skip(usize::from(bits));
                let run = usize::from(run);
                if bits == 0 || run > zeros {
                    return Err(INVALID);
                }
                zeros -= run;
                position -= run;
            }
        }
        Ok(token.coefficients)
    }

    fn samples(&mut self, depths: [u8; 2], out: &mut [u16]) -> Result<()> {
        let len = read_samples(self.reader.aligned_bytes(), depths, out)?;
        self.reader.skip(8 * len);
        Ok(())
    }

    #[inline(always)]
    fn check(&self) -> Result<()> {
        self.reader.check()
    }
}
