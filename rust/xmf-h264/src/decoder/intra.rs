use crate::common::intra::{middle, smooth, Around4x4, Intra16x16, Intra4x4, IntraChroma};
use crate::error::{corrupt, Result};

const NOT_AVAILABLE: crate::DecodeError = corrupt("intra prediction from missing samples");

/// Which samples around a block can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Available {
    pub left: bool,
    pub above: bool,
    pub corner: bool,
}

/// The mode of a 4x4 or 8x8 block, with an average of the samples that are there.
pub fn block_mode(mode: u8, available: Available) -> Result<Intra4x4> {
    let Available { left, above, corner } = available;
    let (mode, is_valid) = match mode {
        0 => (Intra4x4::Vertical, above),
        1 => (Intra4x4::Horizontal, left),
        2 => {
            let mode = match (left, above) {
                (true, true) => Intra4x4::Dc,
                (true, false) => Intra4x4::DcLeft,
                (false, true) => Intra4x4::DcAbove,
                (false, false) => Intra4x4::DcMiddle,
            };
            (mode, true)
        }
        3 => (Intra4x4::DiagonalDownLeft, above),
        4 => (Intra4x4::DiagonalDownRight, left && above && corner),
        5 => (Intra4x4::VerticalRight, left && above && corner),
        6 => (Intra4x4::HorizontalDown, left && above && corner),
        7 => (Intra4x4::VerticalLeft, above),
        _ => (Intra4x4::HorizontalUp, left),
    };
    if is_valid {
        Ok(mode)
    } else {
        Err(NOT_AVAILABLE)
    }
}

/// The same for the luma of a macroblock.
pub fn mode_16x16(mode: u32, available: Available) -> Result<Intra16x16> {
    let Available { left, above, corner } = available;
    match mode {
        0 if above => Ok(Intra16x16::Vertical),
        1 if left => Ok(Intra16x16::Horizontal),
        2 => Ok(match (left, above) {
            (true, true) => Intra16x16::Dc,
            (true, false) => Intra16x16::DcLeft,
            (false, true) => Intra16x16::DcAbove,
            (false, false) => Intra16x16::DcMiddle,
        }),
        3 if left && above && corner => Ok(Intra16x16::Plane),
        _ => Err(NOT_AVAILABLE),
    }
}

/// The same for the chroma of a macroblock.
pub fn mode_chroma(mode: u8, available: Available) -> Result<IntraChroma> {
    let Available { left, above, corner } = available;
    match mode {
        0 => Ok(match (left, above) {
            (true, true) => IntraChroma::Dc,
            (true, false) => IntraChroma::DcLeft,
            (false, true) => IntraChroma::DcAbove,
            (false, false) => IntraChroma::DcMiddle,
        }),
        1 if left => Ok(IntraChroma::Horizontal),
        2 if above => Ok(IntraChroma::Vertical),
        3 if left && above && corner => Ok(IntraChroma::Plane),
        _ => Err(NOT_AVAILABLE),
    }
}

/// The samples around the 4x4 block at `at`. Those above on the right are repeated if they are missing.
#[inline]
pub fn around_4x4(plane: &[u8], at: usize, stride: usize, has_right: bool) -> Around4x4 {
    let samples = &plane[at - stride - 1..][..4 * stride + 9];
    let mut above: [u8; 8] = samples[1..9].try_into().expect("the slice has this length");
    if !has_right {
        above = std::array::from_fn(|x| above[x.min(3)]);
    }
    Around4x4 {
        above,
        left: std::array::from_fn(|y| samples[(y + 1) * stride]),
        corner: samples[0],
    }
}

/// Samples around an 8x8 block, after their filter.
#[derive(Debug, Clone, Copy)]
pub struct Around8x8 {
    /// The 8 samples above, then the 8 at their right.
    above: [u8; 16],
    left: [u8; 8],
    corner: u8,
}

impl Around8x8 {
    /// Reads and filters the samples around the block at `at`. Those that are missing have no meaning.
    pub fn new(plane: &[u8], at: usize, stride: usize, available: Available, has_right: bool) -> Self {
        let samples = &plane[at - stride - 1..][..8 * stride + 17];
        let mut above: [u8; 16] = samples[1..17].try_into().expect("the slice has this length");
        if !has_right {
            above = std::array::from_fn(|x| above[x.min(7)]);
        }
        let left: [u8; 8] = std::array::from_fn(|y| samples[(y + 1) * stride]);
        let corner = samples[0];
        // At each end, the last sample replaces the missing one.
        let before = |first: u8| if available.corner { corner } else { first };
        let filtered = |samples: &[u8], i: usize| {
            let previous = if i == 0 { before(samples[0]) } else { samples[i - 1] };
            smooth(previous, samples[i], samples[(i + 1).min(samples.len() - 1)])
        };
        Self {
            above: std::array::from_fn(|x| filtered(&above, x)),
            left: std::array::from_fn(|y| filtered(&left, y)),
            corner: match (available.left, available.above) {
                (true, true) => smooth(left[0], corner, above[0]),
                (true, false) => smooth(left[0], corner, corner),
                (false, true) => smooth(corner, corner, above[0]),
                (false, false) => corner,
            },
        }
    }
}

/// Predicts an 8x8 block of the luma.
pub fn predict_8x8(mode: Intra4x4, around: &Around8x8) -> [[u8; 8]; 8] {
    let Around8x8 { above, left, corner } = around;
    let average = |samples: &[&[u8]], shift: u32| {
        let sum: u16 = samples.iter().copied().flatten().map(|&sample| u16::from(sample)).sum();
        [[((sum + (1 << (shift - 1))) >> shift) as u8; 8]; 8]
    };
    let block = |sample: &dyn Fn(usize, usize) -> u8| std::array::from_fn(|y| std::array::from_fn(|x| sample(x, y)));
    // The samples in one line: the left ones from the bottom, the corner, then those above.
    const CORNER: usize = 8;
    let line: [u8; 17] = std::array::from_fn(|i| match i {
        0..=7 => left[7 - i],
        CORNER => *corner,
        _ => above[i - CORNER - 1],
    });
    let smooth_at = |i: usize| smooth(line[i - 1], line[i], line[i + 1]);
    let middle_at = |i: usize| middle(line[i], line[i + 1]);
    match mode {
        Intra4x4::Vertical => [std::array::from_fn(|x| above[x]); 8],
        Intra4x4::Horizontal => left.map(|sample| [sample; 8]),
        Intra4x4::Dc => average(&[&above[..8], left], 4),
        Intra4x4::DcLeft => average(&[left], 3),
        Intra4x4::DcAbove => average(&[&above[..8]], 3),
        Intra4x4::DcMiddle => [[128; 8]; 8],
        Intra4x4::DiagonalDownLeft => {
            block(&|x, y| smooth(above[x + y], above[(x + y + 1).min(15)], above[(x + y + 2).min(15)]))
        }
        Intra4x4::DiagonalDownRight => block(&|x, y| smooth_at(CORNER + x - y)),
        Intra4x4::VerticalRight => block(&|x, y| {
            if 2 * x + 1 < y {
                smooth_at(CORNER + 1 + 2 * x - y)
            } else {
                let i = CORNER + x - y / 2;
                if y % 2 == 0 {
                    middle_at(i)
                } else {
                    smooth_at(i)
                }
            }
        }),
        Intra4x4::HorizontalDown => block(&|x, y| {
            if 2 * y + 1 < x {
                smooth_at(CORNER - 1 + x - 2 * y)
            } else {
                let i = CORNER + x / 2 - y;
                if x % 2 == 0 {
                    middle_at(i - 1)
                } else {
                    smooth_at(i)
                }
            }
        }),
        Intra4x4::VerticalLeft => block(&|x, y| {
            let i = x + y / 2;
            if y % 2 == 0 {
                middle(above[i], above[i + 1])
            } else {
                smooth(above[i], above[i + 1], above[i + 2])
            }
        }),
        Intra4x4::HorizontalUp => block(&|x, y| {
            let i = y + x / 2;
            let left = |i: usize| left[i.min(7)];
            if x % 2 == 0 {
                middle(left(i), left(i + 1))
            } else {
                smooth(left(i), left(i + 1), left(i + 2))
            }
        }),
    }
}
