//! Index of the blocks of a picture by the sum of their samples.
//!
//! A block that moved far away has the same sum, which is a fast way to find it on a screen.

use std::sync::OnceLock;

use super::distortion::sad;
use super::lines::sums_of_eight;
use super::motion::sum_of_8x8;
use super::picture::Picture;
use crate::common::memory::filled;

/// Side of the blocks.
const SIDE: usize = 8;
const SUM_COUNT: usize = SIDE * SIDE * 255 + 1;
/// Cost of a block in proportion of the quantizer step, and what is added to the step.
const COST_BY_STEP: u32 = 30;
const ADDED_STEP: u32 = 160;

/// Quantizer steps, in sixteenths.
static STEPS: [u16; 52] = [
    10, 11, 13, 14, 16, 18, 20, 22, 26, 28, 32, 36, 40, 44, 52, 56, 64, 72, 80, 88, 104, 112, 128, 144, 160, 176, 208,
    224, 256, 288, 320, 352, 416, 448, 512, 576, 640, 704, 832, 896, 1024, 1152, 1280, 1408, 1664, 1792, 2048, 2304,
    2560, 2816, 3328, 3584,
];

/// Cost above which a longer search of a 16x16 block is worth it, in a picture encoded with this average quantizer.
pub(super) fn threshold_16x16(average_quantizer: i32) -> u32 {
    let step = u32::from(STEPS[average_quantizer.clamp(0, 51) as usize]);
    (COST_BY_STEP * (step + ADDED_STEP)) >> 3
}

/// The same for an 8x8 block, from the one of a 16x16 block.
pub(super) fn threshold_8x8(threshold_16x16: u32) -> u32 {
    threshold_16x16 >> 2
}

/// The positions of the blocks of 8x8 of a picture, by sum of samples.
pub(super) struct Features<'a> {
    source: &'a Picture,
    reference: &'a Picture,
    /// The index for the blocks that are probably searched.
    likely: &'a Index,
    /// The one for the others, which is only made if it is needed. It is `None` if there is not enough memory.
    others: OnceLock<Option<Index>>,
    pub(super) threshold: u32,
}

impl<'a> Features<'a> {
    /// Prepares the search of blocks of `source` in `reference`. `index` receives the result.
    ///
    /// `unknown` has the blocks of the source whose motion is not known. `threshold` is the cost above which a block is
    /// searched, and `decoded` the picture for this cost.
    ///
    /// Returns `None` if there is not enough memory.
    pub(super) fn new(
        source: &'a Picture,
        reference: &'a Picture,
        decoded: &Picture,
        threshold: u32,
        unknown: impl Iterator<Item = usize>,
        index: &'a mut Index,
    ) -> Option<Self> {
        let is_likely = |samples: &[u8], at: usize, stride: usize| {
            let decoded = &decoded.planes[0].samples()[at..];
            sad::<8, 8>(samples, stride, decoded, stride) as u32 >= threshold / 2
        };
        index.clear();
        for block in unknown {
            let (samples, at, stride) = block_8x8(source, block);
            if is_likely(samples, at, stride) {
                index.is_searched[usize::from(sum_of_8x8(samples, stride))] = true;
            }
        }
        index.read(reference)?;
        Some(Features {
            source,
            reference,
            likely: index,
            others: OnceLock::new(),
            threshold,
        })
    }

    /// Whether some positions were missing.
    pub(super) fn is_out_of_memory(&self) -> bool {
        matches!(self.others.get(), Some(None))
    }

    /// The positions of the blocks with the same sum as a block of the source, in raster order.
    pub(super) fn positions(&self, sum: u16) -> impl Iterator<Item = [u16; 2]> + '_ {
        let index = if self.likely.is_searched[usize::from(sum)] {
            Some(self.likely)
        } else {
            self.others.get_or_init(|| self.index_others()).as_ref()
        };
        index.into_iter().flat_map(move |index| index.positions(sum))
    }

    #[cold]
    fn index_others(&self) -> Option<Index> {
        let mut index = Index::new()?;
        let plane = &self.source.planes[0];
        for block in 0..plane.width() / 8 * (plane.height() / 8) {
            let (samples, _, stride) = block_8x8(self.source, block);
            let sum = usize::from(sum_of_8x8(samples, stride));
            index.is_searched[sum] = !self.likely.is_searched[sum];
        }
        index.read(self.reference)?;
        Some(index)
    }
}

/// The samples from an 8x8 block, its position in the plane and the stride.
fn block_8x8(picture: &Picture, block: usize) -> (&[u8], usize, usize) {
    let plane = &picture.planes[0];
    let columns = plane.width() / 8;
    let at = plane.position(block % columns * 8, block / columns * 8);
    (&plane.samples()[at..], at, plane.stride())
}

/// A position in the index, which is the end of the list of a sum.
const END: u32 = u32::MAX;

/// Lists of positions for some sums.
#[derive(Debug, Clone)]
pub(super) struct Index {
    /// Whether each sum is searched. The others are not in the index, because finding their positions takes time.
    is_searched: Vec<bool>,
    /// First entry with each sum.
    first: Vec<u32>,
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    position: [u16; 2],
    /// The next entry with the same sum.
    next: u32,
}

impl Index {
    /// Returns `None` if there is not enough memory.
    pub(super) fn new() -> Option<Self> {
        Some(Index {
            is_searched: filled(false, SUM_COUNT)?,
            first: filled(END, SUM_COUNT)?,
            entries: Vec::new(),
        })
    }

    fn clear(&mut self) {
        self.is_searched.fill(false);
        self.first.fill(END);
        self.entries.clear();
    }

    /// Adds the positions of the sums to search in a picture. Returns `None` if there is not enough memory.
    fn read(&mut self, picture: &Picture) -> Option<()> {
        if !self.is_searched.contains(&true) {
            return Some(());
        }
        let plane = &picture.planes[0];
        let row = |y: usize| &plane.samples()[plane.position(0, y)..][..plane.width()];
        // The last column and the last row of blocks are not used.
        let (width, height) = (plane.width() - SIDE, plane.height() - SIDE);
        // Sums of the columns of 8 samples, then of the blocks.
        let mut columns = filled(0u16, plane.width())?;
        let mut values = filled(0, plane.width())?;
        let mut sums = filled(0, plane.width())?;
        for y in height..height + SIDE - 1 {
            for (column, &sample) in columns.iter_mut().zip(row(y)) {
                *column += u16::from(sample);
            }
        }
        // From the last position to the first one, so that each entry is the first of its list.
        for y in (0..height).rev() {
            for (column, &sample) in columns.iter_mut().zip(row(y)) {
                *column += u16::from(sample);
            }
            values.copy_from_slice(&columns);
            sums_of_eight(&mut values, &mut sums);
            self.entries.try_reserve(width).ok()?;
            for (x, &sum) in sums[..width].iter().enumerate().rev() {
                if self.is_searched[usize::from(sum)] {
                    let next = std::mem::replace(&mut self.first[usize::from(sum)], self.entries.len() as u32);
                    self.entries.push(Entry {
                        position: [x as u16, y as u16],
                        next,
                    });
                }
            }
            for (column, &sample) in columns.iter_mut().zip(row(y + SIDE - 1)) {
                *column -= u16::from(sample);
            }
        }
        Some(())
    }

    fn positions(&self, sum: u16) -> impl Iterator<Item = [u16; 2]> + '_ {
        let entry = |index: u32| self.entries.get(index as usize);
        std::iter::successors(entry(self.first[usize::from(sum)]), move |last| entry(last.next))
            .map(|entry| entry.position)
    }
}
