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
/// Number of positions that are tested together.
const GROUP: usize = 8;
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

/// Number of positions of a list that follow each other in memory, with the link to the next ones. This is the size of a
/// line of the cache.
const LINKED: usize = 16;
/// The end of a list.
const END: u32 = 0;

/// Lists of positions for some sums.
#[derive(Debug, Clone)]
pub(super) struct Index {
    /// Whether each sum is searched. The others are not in the index, because finding their positions takes time.
    is_searched: Vec<bool>,
    /// Place of the first position with each sum in `entries`.
    first: Vec<u32>,
    /// Groups of [`LINKED`] entries. The last one is the place of the next position with the same sum, and the others are
    /// positions, with the row in the high bits. The first group is not used.
    entries: Vec<u32>,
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
        self.entries.resize(LINKED, 0);
        // Sums of the columns of 8 samples, then of the blocks.
        let mut columns = filled(0u16, plane.width())?;
        let mut sums = filled(0, plane.width())?;
        for y in height..height + SIDE {
            for (column, &sample) in columns.iter_mut().zip(row(y)) {
                *column += u16::from(sample);
            }
        }
        // From the last position to the first one, so that each entry is the first of its list.
        for y in (0..height).rev() {
            for ((column, &first), &last) in columns.iter_mut().zip(row(y)).zip(row(y + SIDE)) {
                *column = column.wrapping_add(first.into()).wrapping_sub(last.into());
            }
            sums_of_eight(&columns, &mut sums);
            self.add_row(&sums[..width], y)?;
        }
        Some(())
    }

    /// Adds the positions of a row, from the last one.
    fn add_row(&mut self, sums: &[u16], y: usize) -> Option<()> {
        let is_searched: &[bool; SUM_COUNT] = self.is_searched[..].try_into().ok()?;
        // Each position may need a group.
        self.entries.try_reserve(LINKED * sums.len()).ok()?;
        let mut add = |x: usize, sum: u16| {
            let sum = usize::from(sum);
            if is_searched[sum] {
                let first = &mut self.first[sum];
                if *first as usize % LINKED == 0 {
                    // The group is full, or this is the end of the list.
                    let last = self.entries.len() + LINKED - 1;
                    self.entries.resize(last, 0);
                    self.entries.push(*first);
                    *first = last as u32;
                }
                *first -= 1;
                self.entries[*first as usize] = (y << 16 | x) as u32;
            }
        };
        let groups = sums.chunks_exact(GROUP);
        let start = sums.len() - groups.remainder().len();
        for (x, &sum) in groups.remainder().iter().enumerate().rev() {
            add(start + x, sum);
        }
        for (group, sums) in groups.enumerate().rev() {
            // Most groups have no position to add. One branch is enough for them.
            let sums: &[u16; GROUP] = sums.try_into().expect("the chunk has this length");
            let [a, b, c, d, e, f, g, h] = sums.map(|sum| is_searched[usize::from(sum)]);
            if a | b | c | d | e | f | g | h {
                for (x, &sum) in sums.iter().enumerate().rev() {
                    add(GROUP * group + x, sum);
                }
            }
        }
        Some(())
    }

    fn positions(&self, sum: u16) -> impl Iterator<Item = [u16; 2]> + '_ {
        let mut place = self.first[usize::from(sum)];
        std::iter::from_fn(move || {
            if place as usize % LINKED == LINKED - 1 {
                place = self.entries[place as usize];
            }
            if place == END {
                return None;
            }
            let position = *self.entries.get(place as usize)?;
            place += 1;
            Some([position as u16, (position >> 16) as u16])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::test_samples;

    #[test]
    fn finds_all_the_blocks_with_the_same_sum() {
        let mut picture = Picture::new(4, 3).expect("there is enough memory");
        let plane = &mut picture.planes[0];
        let (width, height) = (plane.width(), plane.height());
        let samples = test_samples(width).into_iter().next().expect("there are some");
        for (x, y) in (0..height).flat_map(|y| (0..width).map(move |x| (x, y))) {
            // Flat parts, so that some sums are there many times.
            let at = plane.position(x, y);
            plane.samples_mut()[at] = if x / 12 % 2 == 0 {
                90
            } else {
                samples[(x * 7 + y) % width] & 3
            };
        }

        let mut index = Index::new().expect("there is enough memory");
        // The second time, the index has the positions of the first one.
        for _ in 0..2 {
            index.clear();
            index
                .is_searched
                .iter_mut()
                .step_by(3)
                .for_each(|searched| *searched = true);
            index.read(&picture).expect("there is enough memory");
            let plane = &picture.planes[0];
            let mut expected = vec![Vec::new(); SUM_COUNT];
            for (x, y) in (0..height - 8).flat_map(|y| (0..width - 8).map(move |x| (x, y))) {
                let sum = sum_of_8x8(&plane.samples()[plane.position(x, y)..], plane.stride());
                if sum % 3 == 0 {
                    expected[usize::from(sum)].push([x as u16, y as u16]);
                }
            }
            assert!(expected.iter().any(|positions| positions.len() > 2 * LINKED));
            for (sum, expected) in expected.into_iter().enumerate() {
                assert_eq!(index.positions(sum as u16).collect::<Vec<_>>(), expected);
            }
        }
    }
}
