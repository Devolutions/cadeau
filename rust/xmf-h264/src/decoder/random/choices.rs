use super::bits::Random;
use crate::decoder::syntax::{BlockKind, PCM_TYPE};

/// Chooses what the macroblocks are made of. The choices can be invalid, for example a mode that needs samples that
/// are not there. The macroblock is then written again.
#[derive(Debug, Clone)]
pub struct Choices {
    pub random: Random,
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
            60..=97 => 1 + self.random.below(24),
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

    pub fn pattern(&mut self) -> u32 {
        if self.random.chance(self.emptiness) {
            0
        } else {
            self.random.below(48)
        }
    }

    pub fn qp_difference(&mut self) -> i32 {
        let difference = if self.random.chance(30) {
            // This stays in the range of the quantizer, or wraps around.
            self.random.between(-8, 8)
        } else {
            0
        };
        self.qp = (self.qp + difference + 52) % 52;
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
    /// They are small enough for the transform, which has 16 bits.
    pub fn coefficients(&mut self, kind: BlockKind, len: usize) -> Vec<(usize, i32)> {
        let is_chroma = matches!(kind, BlockKind::ChromaDc | BlockKind::ChromaAc);
        let qp = if is_chroma { (self.qp + 12).min(51) } else { self.qp };
        let mut budget = (12_000 / ((29 << (qp / 6)) * self.gain)).max(1);
        // CABAC does not write that a block of 8x8 is empty.
        if kind != BlockKind::Luma8x8 && self.random.chance(self.emptiness) {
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
