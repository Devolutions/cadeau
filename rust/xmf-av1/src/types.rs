//! Sizes of blocks and transforms, and the modes of the blocks.
//!
//! The values of the enumerations are those of the specification.

/// Defines an enumeration whose values are numbers from 0.
macro_rules! numbered {
    ($(#[$doc:meta])* pub enum $name:ident { $($(#[$variant_doc:meta])* $variant:ident),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(u8)]
        pub enum $name { $($(#[$variant_doc])* $variant),* }

        #[allow(dead_code)] // Not all enumerations need all of them.
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];
            pub const COUNT: usize = Self::ALL.len();

            /// The number that codes this value.
            #[inline(always)]
            pub const fn index(self) -> usize {
                self as usize
            }
        }
    };
}

numbered! {
    /// Size of a block of the mode information.
    pub enum BlockSize {
        B4x4, B4x8, B8x4, B8x8, B8x16, B16x8, B16x16, B16x32, B32x16, B32x32, B32x64, B64x32, B64x64, B64x128,
        B128x64, B128x128, B4x16, B16x4, B8x32, B32x8, B16x64, B64x16,
    }
}

impl BlockSize {
    /// Logarithms of the width and of the height, in units of 4 samples.
    const LOG2: [(u8, u8); Self::COUNT] = [
        (0, 0),
        (0, 1),
        (1, 0),
        (1, 1),
        (1, 2),
        (2, 1),
        (2, 2),
        (2, 3),
        (3, 2),
        (3, 3),
        (3, 4),
        (4, 3),
        (4, 4),
        (4, 5),
        (5, 4),
        (5, 5),
        (0, 2),
        (2, 0),
        (1, 3),
        (3, 1),
        (2, 4),
        (4, 2),
    ];

    /// Returns the size with these logarithms, in units of 4 samples.
    pub const fn from_log2(width: u8, height: u8) -> Option<Self> {
        let mut index = 0;
        while index < Self::COUNT {
            let size = Self::LOG2[index];
            if size.0 == width && size.1 == height {
                return Some(Self::ALL[index]);
            }
            index += 1;
        }
        None
    }

    /// Logarithm of the width in units of 4 samples.
    #[inline(always)]
    pub const fn width4_log2(self) -> usize {
        Self::LOG2[self as usize].0 as usize
    }

    #[inline(always)]
    pub const fn height4_log2(self) -> usize {
        Self::LOG2[self as usize].1 as usize
    }

    #[inline(always)]
    pub const fn width4(self) -> usize {
        1 << self.width4_log2()
    }

    #[inline(always)]
    pub const fn height4(self) -> usize {
        1 << self.height4_log2()
    }

    #[inline(always)]
    pub const fn width(self) -> usize {
        4 << self.width4_log2()
    }

    #[inline(always)]
    pub const fn height(self) -> usize {
        4 << self.height4_log2()
    }

    /// `Subsampled_Size`: size of the block in a plane with half of the samples in both directions. It is at least 4x4.
    #[inline(always)]
    pub const fn halved(self) -> Self {
        const fn build() -> [BlockSize; BlockSize::COUNT] {
            let mut sizes = [BlockSize::B4x4; BlockSize::COUNT];
            let mut index = 0;
            while index < BlockSize::COUNT {
                let (width, height) = BlockSize::LOG2[index];
                if let Some(size) = BlockSize::from_log2(width.saturating_sub(1), height.saturating_sub(1)) {
                    sizes[index] = size;
                }
                index += 1;
            }
            sizes
        }
        const SIZES: [BlockSize; BlockSize::COUNT] = build();
        SIZES[self as usize]
    }

    /// `Max_Tx_Size_Rect`
    #[inline(always)]
    pub const fn largest_tx(self) -> TxSize {
        const fn build() -> [TxSize; BlockSize::COUNT] {
            let mut sizes = [TxSize::T4x4; BlockSize::COUNT];
            let mut index = 0;
            while index < BlockSize::COUNT {
                let (width, height) = BlockSize::LOG2[index];
                let width = if width > 4 { 4 } else { width };
                let height = if height > 4 { 4 } else { height };
                sizes[index] = TxSize::from_log2(width + 2, height + 2);
                index += 1;
            }
            sizes
        }
        const SIZES: [TxSize; BlockSize::COUNT] = build();
        SIZES[self as usize]
    }

    /// `Size_Group`: context of some symbols.
    pub const fn group(self) -> usize {
        let (width, height) = Self::LOG2[self as usize];
        let smallest = if width < height { width } else { height };
        if smallest > 3 {
            3
        } else {
            smallest as usize
        }
    }
}

numbered! {
    pub enum Partition {
        None, Horizontal, Vertical, Split,
        /// Two blocks above, and one below.
        HorizontalA,
        /// One block above, and two below.
        HorizontalB,
        VerticalA, VerticalB, Horizontal4, Vertical4,
    }
}

impl Partition {
    /// `Partition_Subsize`: size of the largest blocks that a square block is cut into. `None` when it is not allowed.
    pub fn block_size(self, square: BlockSize) -> Option<BlockSize> {
        let log2 = square.width4_log2() as u8;
        let half = log2.checked_sub(1);
        match self {
            Self::None => Some(square),
            Self::Horizontal => BlockSize::from_log2(log2, half?),
            Self::Vertical => BlockSize::from_log2(half?, log2),
            Self::Split => BlockSize::from_log2(half?, half?),
            Self::HorizontalA | Self::HorizontalB if log2 > 1 => BlockSize::from_log2(log2, log2 - 1),
            Self::VerticalA | Self::VerticalB if log2 > 1 => BlockSize::from_log2(log2 - 1, log2),
            Self::Horizontal4 if (2..5).contains(&log2) => BlockSize::from_log2(log2, log2 - 2),
            Self::Vertical4 if (2..5).contains(&log2) => BlockSize::from_log2(log2 - 2, log2),
            _ => None,
        }
    }
}

numbered! {
    /// Size of a transform.
    pub enum TxSize {
        T4x4, T8x8, T16x16, T32x32, T64x64, T4x8, T8x4, T8x16, T16x8, T16x32, T32x16, T32x64, T64x32, T4x16, T16x4,
        T8x32, T32x8, T16x64, T64x16,
    }
}

impl TxSize {
    /// Logarithms of the width and of the height, in samples.
    const LOG2: [(u8, u8); Self::COUNT] = [
        (2, 2),
        (3, 3),
        (4, 4),
        (5, 5),
        (6, 6),
        (2, 3),
        (3, 2),
        (3, 4),
        (4, 3),
        (4, 5),
        (5, 4),
        (5, 6),
        (6, 5),
        (2, 4),
        (4, 2),
        (3, 5),
        (5, 3),
        (4, 6),
        (6, 4),
    ];

    /// `find_tx_size()`. The size must exist.
    pub const fn from_log2(width: u8, height: u8) -> Self {
        let mut index = 0;
        while index < Self::COUNT {
            let size = Self::LOG2[index];
            if size.0 == width && size.1 == height {
                return Self::ALL[index];
            }
            index += 1;
        }
        panic!("there is no such transform")
    }

    /// Logarithm of the width in samples.
    #[inline(always)]
    pub const fn width_log2(self) -> usize {
        Self::LOG2[self as usize].0 as usize
    }

    #[inline(always)]
    pub const fn height_log2(self) -> usize {
        Self::LOG2[self as usize].1 as usize
    }

    #[inline(always)]
    pub const fn width(self) -> usize {
        1 << self.width_log2()
    }

    #[inline(always)]
    pub const fn height(self) -> usize {
        1 << self.height_log2()
    }

    #[inline(always)]
    pub const fn width4(self) -> usize {
        self.width() >> 2
    }

    #[inline(always)]
    pub const fn height4(self) -> usize {
        self.height() >> 2
    }

    /// Columns of coefficients that are coded: the others are zeros.
    #[inline(always)]
    pub const fn coded_width_log2(self) -> usize {
        if self.width_log2() > 5 {
            5
        } else {
            self.width_log2()
        }
    }

    #[inline(always)]
    pub const fn coded_height_log2(self) -> usize {
        if self.height_log2() > 5 {
            5
        } else {
            self.height_log2()
        }
    }

    /// `Tx_Size_Sqr`: logarithm of the smallest side, from 0 for 4 samples.
    #[inline(always)]
    pub const fn smallest_side(self) -> usize {
        let (width, height) = Self::LOG2[self as usize];
        (if width < height { width } else { height }) as usize - 2
    }

    /// `Tx_Size_Sqr_Up`: logarithm of the largest side, from 0 for 4 samples.
    #[inline(always)]
    pub const fn largest_side(self) -> usize {
        let (width, height) = Self::LOG2[self as usize];
        (if width > height { width } else { height }) as usize - 2
    }

    /// `Split_Tx_Size`: square transforms are cut in four, and the others in two.
    pub const fn split(self) -> Self {
        let (width, height) = Self::LOG2[self as usize];
        if width == 2 && height == 2 {
            self
        } else if width == height {
            Self::from_log2(width - 1, height - 1)
        } else if width > height {
            Self::from_log2(width - 1, height)
        } else {
            Self::from_log2(width, height - 1)
        }
    }
}

numbered! {
    /// Transforms of the columns, then of the rows.
    pub enum TxType {
        DctDct, AdstDct, DctAdst, AdstAdst, FlipAdstDct, DctFlipAdst, FlipAdstFlipAdst, AdstFlipAdst, FlipAdstAdst,
        Identity, VerticalDct, HorizontalDct, VerticalAdst, HorizontalAdst, VerticalFlipAdst, HorizontalFlipAdst,
    }
}

/// Transform of one dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tx1d {
    Dct,
    Adst,
    /// The result is reversed.
    FlipAdst,
    Identity,
}

/// `get_tx_class()`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxClass {
    TwoDimensions,
    Horizontal,
    Vertical,
}

impl TxType {
    /// Transforms of the columns and of the rows.
    pub const fn parts(self) -> (Tx1d, Tx1d) {
        use Tx1d::{Adst, Dct, FlipAdst, Identity};
        match self {
            Self::DctDct => (Dct, Dct),
            Self::AdstDct => (Adst, Dct),
            Self::DctAdst => (Dct, Adst),
            Self::AdstAdst => (Adst, Adst),
            Self::FlipAdstDct => (FlipAdst, Dct),
            Self::DctFlipAdst => (Dct, FlipAdst),
            Self::FlipAdstFlipAdst => (FlipAdst, FlipAdst),
            Self::AdstFlipAdst => (Adst, FlipAdst),
            Self::FlipAdstAdst => (FlipAdst, Adst),
            Self::Identity => (Identity, Identity),
            Self::VerticalDct => (Dct, Identity),
            Self::HorizontalDct => (Identity, Dct),
            Self::VerticalAdst => (Adst, Identity),
            Self::HorizontalAdst => (Identity, Adst),
            Self::VerticalFlipAdst => (FlipAdst, Identity),
            Self::HorizontalFlipAdst => (Identity, FlipAdst),
        }
    }

    pub const fn class(self) -> TxClass {
        match self {
            Self::VerticalDct | Self::VerticalAdst | Self::VerticalFlipAdst => TxClass::Vertical,
            Self::HorizontalDct | Self::HorizontalAdst | Self::HorizontalFlipAdst => TxClass::Horizontal,
            _ => TxClass::TwoDimensions,
        }
    }
}

numbered! {
    /// Prediction from the samples around the block.
    pub enum IntraMode {
        Dc, Vertical, Horizontal, D45, D135, D113, D157, D203, D67, Smooth, SmoothVertical, SmoothHorizontal, Paeth,
        /// Chroma from luma.
        Cfl,
    }
}

impl IntraMode {
    pub const fn is_directional(self) -> bool {
        matches!(self as u8, 1..=8)
    }

    pub const fn is_smooth(self) -> bool {
        matches!(self, Self::Smooth | Self::SmoothVertical | Self::SmoothHorizontal)
    }

    /// `Mode_To_Angle`
    pub const fn angle(self) -> i32 {
        const ANGLES: [i32; IntraMode::COUNT] = [0, 90, 180, 45, 135, 113, 157, 203, 67, 0, 0, 0, 0, 0];
        ANGLES[self as usize]
    }

    /// `Mode_To_Txfm`: transform of the chroma planes.
    pub const fn tx_type(self) -> TxType {
        match self {
            Self::Dc | Self::D45 | Self::Cfl => TxType::DctDct,
            Self::Vertical | Self::D113 | Self::D67 | Self::SmoothVertical => TxType::AdstDct,
            Self::Horizontal | Self::D157 | Self::D203 | Self::SmoothHorizontal => TxType::DctAdst,
            Self::D135 | Self::Smooth | Self::Paeth => TxType::AdstAdst,
        }
    }
}

numbered! {
    /// Filters of `use_filter_intra`.
    pub enum FilterIntraMode { Dc, Vertical, Horizontal, D157, Paeth }
}

numbered! {
    /// How the motion vectors of a block with one reference are coded.
    pub enum MvMode { Nearest, Near, Global, New }
}

/// Motion in 1/8 of a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[repr(C)]
pub struct MotionVector {
    pub row: i16,
    pub column: i16,
}

/// Reference of a block: [`NO_REF`], [`INTRA_FRAME`], or from [`LAST_FRAME`] to [`ALTREF_FRAME`].
pub type RefFrame = i8;

pub const NO_REF: RefFrame = -1;
pub const INTRA_FRAME: RefFrame = 0;
pub const LAST_FRAME: RefFrame = 1;
pub const LAST2_FRAME: RefFrame = 2;
pub const LAST3_FRAME: RefFrame = 3;
pub const GOLDEN_FRAME: RefFrame = 4;
pub const BWDREF_FRAME: RefFrame = 5;
pub const ALTREF2_FRAME: RefFrame = 6;
pub const ALTREF_FRAME: RefFrame = 7;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_have_their_name() {
        for size in BlockSize::ALL {
            assert_eq!(format!("{size:?}"), format!("B{}x{}", size.width(), size.height()));
            let tx = size.largest_tx();
            assert_eq!((tx.width(), tx.height()), (size.width().min(64), size.height().min(64)));
        }
        for size in TxSize::ALL {
            assert_eq!(format!("{size:?}"), format!("T{}x{}", size.width(), size.height()));
        }
    }

    #[test]
    fn chroma_blocks_have_at_least_4_samples() {
        assert_eq!(BlockSize::B4x4.halved(), BlockSize::B4x4);
        assert_eq!(BlockSize::B4x16.halved(), BlockSize::B4x8);
        assert_eq!(BlockSize::B128x64.halved(), BlockSize::B64x32);
    }

    #[test]
    fn partitions_give_the_sizes_of_the_specification() {
        use BlockSize::*;
        let sizes =
            |partition: Partition| [B8x8, B16x16, B32x32, B64x64, B128x128].map(|square| partition.block_size(square));
        assert_eq!(
            sizes(Partition::Split),
            [Some(B4x4), Some(B8x8), Some(B16x16), Some(B32x32), Some(B64x64)]
        );
        assert_eq!(
            sizes(Partition::VerticalB),
            [None, Some(B8x16), Some(B16x32), Some(B32x64), Some(B64x128)]
        );
        assert_eq!(
            sizes(Partition::Horizontal4),
            [None, Some(B16x4), Some(B32x8), Some(B64x16), None]
        );
    }
}
