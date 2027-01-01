use super::syntax::NO_BLOCK;

/// What the decoder keeps about each macroblock until the picture is complete.
///
/// The next macroblocks use it as context, then the deblocking filter.
#[derive(Debug, Clone, Copy)]
pub struct MacroblockInfo {
    /// Number of the slice. If it is before those of the picture, the macroblock is not decoded yet.
    pub slice: u32,
    pub kind: Kind,
    pub has_transform_8x8: bool,
    /// Whether a motion partition covers the whole macroblock.
    pub is_whole: bool,
    /// Quantizer of the luma. It can be negative with more than 8 bits.
    pub qp: i8,
    /// Coded block pattern: 4 bits for the luma blocks of 8x8, then the value for the chroma.
    pub pattern: u8,
    /// Whether the blocks with the first coefficients have any: luma, Cb and Cr.
    pub dc_counts: [u8; 3],
    /// Mode of the intra chroma prediction.
    pub chroma_mode: u8,
    /// The 8x8 blocks with an index in the reference list that is above 0 and in the stream, as a bit mask.
    pub later_references: [u8; 2],
    /// Number of coefficients of each 4x4 block in raster order: 16 places for each plane, even if it has fewer blocks.
    pub counts: [u8; 48],
    /// Intra mode of each luma block of 4x4.
    pub modes: [u8; 16],
    /// Bit mask of the luma blocks with coefficients.
    pub coded_blocks: u16,
}

/// Absolute differences between the vectors and the predicted ones, for each list and 4x4 block. At most 255.
pub type VectorDifferences = [[[u8; 2]; 16]; 2];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Intra prediction of blocks of 4x4 or 8x8.
    IntraBlocks,
    Intra16x16,
    /// The samples are in the stream.
    Samples,
    Inter,
    /// B macroblock with a direct prediction of 16x16 and coefficients.
    Direct,
    Skipped,
}

impl Kind {
    #[inline]
    pub fn is_intra(self) -> bool {
        matches!(self, Self::IntraBlocks | Self::Intra16x16 | Self::Samples)
    }
}

/// The intra mode of blocks that do not have one: the average.
pub const DC_MODE: u8 = 2;

impl MacroblockInfo {
    pub const EMPTY: Self = Self {
        slice: 0,
        kind: Kind::Skipped,
        has_transform_8x8: false,
        is_whole: false,
        qp: 0,
        pattern: 0,
        dc_counts: [0; 3],
        chroma_mode: 0,
        later_references: [0; 2],
        counts: [0; 48],
        modes: [DC_MODE; 16],
        coded_blocks: 0,
    };
}

/// The macroblocks around the current one that are in the same slice, by address.
#[derive(Debug, Clone, Copy, Default)]
pub struct Neighbors {
    pub left: Option<usize>,
    pub above: Option<usize>,
    pub above_right: Option<usize>,
    pub above_left: Option<usize>,
}

impl Neighbors {
    pub fn new(infos: &[MacroblockInfo], address: usize, width: usize, slice: u32) -> Self {
        let column = address % width;
        let near = |is_inside: bool, distance: usize| {
            let address = address.checked_sub(distance).filter(|_| is_inside)?;
            (infos[address].slice == slice).then_some(address)
        };
        Self {
            left: near(column > 0, 1),
            above: near(true, width),
            above_right: near(column + 1 < width, width.wrapping_sub(1)),
            above_left: near(column > 0, width + 1),
        }
    }
}

/// Numbers of coefficients on the left of and above the block `index` of a plane with `W` blocks per row, and `LEN` in
/// all.
///
/// The blocks of the plane start at `first` in [`MacroblockInfo::counts`].
#[inline(always)]
pub fn counts_around<const W: usize, const LEN: usize>(
    counts: &[u8; 48],
    left: Option<&MacroblockInfo>,
    above: Option<&MacroblockInfo>,
    first: usize,
    index: usize,
) -> [u8; 2] {
    let block = first + index;
    [
        if index % W > 0 {
            counts[block - 1]
        } else {
            left.map_or(NO_BLOCK, |left| left.counts[block + W - 1])
        },
        if index >= W {
            counts[block - W]
        } else {
            above.map_or(NO_BLOCK, |above| above.counts[block + LEN - W])
        },
    ]
}

/// How a macroblock is divided for motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Whole,
    /// Two partitions of 16x8.
    Rows,
    /// Two partitions of 8x16.
    Columns,
}

/// The lists that a partition uses.
pub type Lists = [bool; 2];

const FIRST: Lists = [true, false];
const SECOND: Lists = [false, true];
const BOTH: Lists = [true, true];

/// The shape and the lists of a macroblock of a B slice, for types 1 to 21.
pub fn b_partitions(kind: u32) -> Option<(Shape, [Lists; 2])> {
    const PAIRS: [[Lists; 2]; 9] = [
        [FIRST, FIRST],
        [SECOND, SECOND],
        [FIRST, SECOND],
        [SECOND, FIRST],
        [FIRST, BOTH],
        [SECOND, BOTH],
        [BOTH, FIRST],
        [BOTH, SECOND],
        [BOTH, BOTH],
    ];
    match kind {
        1..=3 => Some((Shape::Whole, [[FIRST, SECOND, BOTH][kind as usize - 1]; 2])),
        4..=21 => {
            let shape = if kind % 2 == 0 { Shape::Rows } else { Shape::Columns };
            Some((shape, PAIRS[(kind as usize - 4) / 2]))
        }
        _ => None,
    }
}

/// How a block of 8x8 is divided: the lists, then the width and the height of its partitions in blocks of 4x4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubType {
    /// No list for a direct prediction.
    pub lists: Lists,
    pub size: [usize; 2],
}

impl SubType {
    pub const DIRECT: Self = Self {
        lists: [false; 2],
        size: [1, 1],
    };

    pub fn p(kind: u32) -> Option<Self> {
        let size = *[[2, 2], [2, 1], [1, 2], [1, 1]].get(kind as usize)?;
        Some(Self { lists: FIRST, size })
    }

    pub fn b(kind: u32) -> Option<Self> {
        const TYPES: [(Lists, [usize; 2]); 12] = [
            (FIRST, [2, 2]),
            (SECOND, [2, 2]),
            (BOTH, [2, 2]),
            (FIRST, [2, 1]),
            (FIRST, [1, 2]),
            (SECOND, [2, 1]),
            (SECOND, [1, 2]),
            (BOTH, [2, 1]),
            (BOTH, [1, 2]),
            (FIRST, [1, 1]),
            (SECOND, [1, 1]),
            (BOTH, [1, 1]),
        ];
        match kind {
            0 => Some(Self::DIRECT),
            _ => TYPES.get(kind as usize - 1).map(|&(lists, size)| Self { lists, size }),
        }
    }

    pub fn is_direct(self) -> bool {
        self.lists == [false; 2]
    }
}
