use super::bits::Random;
use crate::decoder::samples::ChromaFormat;
use crate::decoder::sets::SampleFormat;
use crate::decoder::syntax::{BlockKind, PCM_TYPE};

/// Chooses what the macroblocks are made of. The choices can be invalid, for example a mode that needs samples that
/// are not there. The macroblock is then written again.
#[derive(Debug, Clone)]
pub struct Choices {
    pub random: Random,
    pub format: SampleFormat,
    /// Quantizer, plus the offset of the bit depth.
    pub qp: i32,
    /// How much larger than flat ones the scaling lists can be.
    pub gain: i32,
    /// How many macroblocks out of 100 are skipped, or have blocks without coefficients.
    pub emptiness: u32,
}

impl Choices {
    pub fn is_skipped(&mut self) -> bool {
        self.random.chance(self.emptiness)
    }

    pub fn intra_type(&mut self) -> u32 {
        match self.random.below(100) {
            0..=59 => 0,
            60..=97 if self.format.chroma.is_subsampled() => 1 + self.random.below(24),
            // Without the types that have a value for the chroma.
            60..=97 => 1 + self.random.below(4) + 12 * self.random.below(2),
            _ => PCM_TYPE,
        }
    }

    /// A type among the first `inter` ones, or an intra one.
    pub fn inter_type(&mut self, inter: u32) -> Result<u32, u32> {
        if self.random.chance(15) {
            Err(self.intra_type())
        } else if self.random.chance(30) {
            Ok(if inter > 5 { 22 } else { 3 }) // Four blocks of 8x8.
        } else {
            Ok(self.random.below(inter))
        }
    }

    pub fn intra_mode(&mut self) -> Option<u8> {
        self.random.chance(60).then(|| self.random.below(8) as u8)
    }

    pub fn pattern(&mut self, has_chroma: bool) -> u32 {
        if self.random.chance(self.emptiness) {
            0
        } else {
            self.random.below(if has_chroma { 48 } else { 16 })
        }
    }

    pub fn qp_difference(&mut self) -> i32 {
        let difference = if self.random.chance(30) {
            // This stays in the range of the quantizer, or wraps around.
            self.random.between(-8, 8)
        } else {
            0
        };
        let count = 52 + self.format.qp_offset(0);
        self.qp = (self.qp + difference + count) % count;
        difference
    }

    pub fn vector_difference(&mut self) -> [i16; 2] {
        [0; 2].map(|_: i16| match self.random.below(10) {
            0..=3 => 0,
            4..=8 => self.random.between(-9, 9) as i16,
            _ => self.random.between(-90, 90) as i16,
        })
    }

    /// The coefficients of a block: their position and value, from the lowest frequency.
    ///
    /// They are small enough for the transform, which has 16 bits for samples of 8 bits. `can_be_empty` is whether the
    /// stream tells if there are any.
    pub fn coefficients(&mut self, kind: BlockKind, plane: usize, len: usize, can_be_empty: bool) -> Vec<(usize, i32)> {
        let is_chroma = plane > 0 || matches!(kind, BlockKind::ChromaDc | BlockKind::ChromaAc);
        let offset = self.format.qp_offset(is_chroma.into());
        let mut qp = self.qp - self.format.qp_offset(0) + offset;
        if is_chroma {
            let is_tall = self.format.chroma == ChromaFormat::Yuv422;
            qp = (qp + 12).clamp(0, 51 + offset) + if is_tall { 3 } else { 0 };
        }
        let max = 12_000 << (self.format.depth(is_chroma.into()) - 8);
        let mut budget = (max / ((29 << (qp / 6)) * self.gain)).max(1);
        if can_be_empty && self.random.chance(self.emptiness) {
            return Vec::new();
        }
        let density = 1 + self.random.below(100);
        let mut coefficients = Vec::new();
        for position in 0..len {
            let is_last_chance = coefficients.is_empty() && position + 1 == len;
            if budget > 0 && (self.random.chance(density) || is_last_chance) {
                let max = if self.random.chance(85) { 3 } else { 1000 };
                let size = self.random.between(1, budget.min(max));
                budget -= size;
                coefficients.push((position, if self.random.chance(50) { size } else { -size }));
            }
        }
        coefficients
    }
}
