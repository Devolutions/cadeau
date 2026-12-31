//! Loop restoration: section 7.17 of the specification.
//!
//! It works in place, in stripes of 64 rows of luma samples. A stripe does not use the result of the others: around it,
//! the samples are those from before CDEF, and [`StripeEdges`] has them.

use super::superres::Scaler;
use super::{round_up, self_guided, wiener};
use crate::block::RestorationFilter;
use crate::memory::{reserve, OutOfMemory};
use crate::picture::{Grid, Plane};
use crate::sample::Sample;
use crate::threads::run_jobs;

/// Rows of luma samples in a stripe. The first one has 8 less.
const STRIPE: usize = 64;
const STRIPE_OFFSET: usize = 8;
/// Samples that the filters read on each side of a sample.
pub(super) const MARGIN: usize = 3;
/// Rows that are kept on each side of the ends of the stripes.
const EDGE_ROWS: usize = 2;
/// More samples after each row, so that vectors can read there. They change nothing.
const PADDING: usize = 8;

/// Rows of a plane around the ends of the stripes, from before CDEF.
#[derive(Debug, Clone)]
pub struct StripeEdges<S> {
    rows: Plane<S>,
    /// Visible rows of the plane, and their subsampling.
    height: usize,
    shift: u32,
}

/// Rows of a stripe, from the first one.
fn stripe_start(stripe: usize, shift: u32) -> usize {
    (stripe * STRIPE).saturating_sub(STRIPE_OFFSET) >> shift
}

impl<S: Sample> StripeEdges<S> {
    /// `height` is the number of visible rows of luma samples, and `shift` the subsampling of the rows.
    pub fn new(height: u32, shift: u32) -> Self {
        Self {
            rows: Plane::default(),
            height: round_up(height, shift),
            shift,
        }
    }

    /// Keeps a row if it is needed. They come in order.
    pub fn add(&mut self, row: usize, samples: &[S]) -> Result<(), OutOfMemory> {
        // Whether the row is near the start of a stripe that is in the frame, but not the first one.
        let is_needed = |row: usize| {
            let position = row + EDGE_ROWS + (STRIPE_OFFSET >> self.shift);
            let (stripe, distance) = (position / (STRIPE >> self.shift), position % (STRIPE >> self.shift));
            stripe > 0 && distance < 2 * EDGE_ROWS && stripe_start(stripe, self.shift) < self.height
        };
        if row >= self.height {
            return Ok(());
        }
        // The last row is repeated.
        let count = if row + 1 == self.height { EDGE_ROWS } else { 1 };
        for _ in (row..row + count).filter(|row| is_needed(*row)) {
            reserve(&mut self.rows.samples, samples.len())?;
            self.rows.samples.extend_from_slice(samples);
            self.rows.height += 1;
        }
        (self.rows.stride, self.rows.width) = (samples.len(), samples.len());
        Ok(())
    }

    pub fn scale(&self, scaler: &Scaler, bit_depth: u8) -> Result<Self, OutOfMemory> {
        Ok(Self {
            rows: scaler.scale(&self.rows, self.rows.height, bit_depth)?,
            ..*self
        })
    }

    /// Returns the two rows before a stripe, and the two rows after it.
    fn around(&self, stripe: usize) -> (Option<[&[S]; 2]>, Option<[&[S]; 2]>) {
        let pair =
            |start: usize| (start + 1 < self.rows.height).then(|| [self.rows.row(start), self.rows.row(start + 1)]);
        let before = stripe.checked_sub(1).and_then(|before| pair(before * 2 * EDGE_ROWS));
        (before, pair(stripe * 2 * EDGE_ROWS + EDGE_ROWS))
    }
}

/// Samples of a stripe before the filters, with the ones around.
pub(super) struct Source<S> {
    samples: Vec<S>,
    stride: usize,
    pub bit_depth: u8,
}

/// Filters a plane that has its visible size. `filters` has the one of each unit.
pub fn filter<S: Sample>(
    plane: &mut Plane<S>,
    edges: &StripeEdges<S>,
    filters: &Grid<RestorationFilter>,
    unit_log2: u32,
    shift: u32,
    bit_depth: u8,
    threads: usize,
) -> Result<(), OutOfMemory> {
    let (stride, width, height) = (plane.stride, plane.width, plane.height);
    let mut stripes = Vec::new();
    let mut rest = &mut plane.samples[..height * stride];
    for stripe in 0.. {
        let (start, end) = (stripe_start(stripe, shift), stripe_start(stripe + 1, shift).min(height));
        if start >= end {
            break;
        }
        let (samples, after) = rest.split_at_mut((end - start) * stride);
        rest = after;
        reserve(&mut stripes, 1)?;
        stripes.push((stripe, samples));
    }

    let results = run_jobs(threads, stripes, |(stripe, samples)| {
        // All rows of a stripe are in the same unit.
        let unit_row = ((stripe * STRIPE) >> shift >> unit_log2).min(filters.rows() - 1);
        let filters = filters.row(unit_row);
        if filters.iter().all(|filter| *filter == RestorationFilter::None) {
            return Ok(());
        }
        let source = Source::new(samples, stride, width, edges.around(stripe), bit_depth)?;
        let mut lines = Vec::new();
        let mut scratch = self_guided::Scratch::default();
        for (column, filter) in filters.iter().enumerate() {
            let start = column << unit_log2;
            let end = if column + 1 == filters.len() {
                width
            } else {
                (column + 1) << unit_log2
            };
            let out = &mut samples[start..];
            match filter {
                RestorationFilter::None => (),
                RestorationFilter::Wiener(taps) => {
                    wiener::filter(&source, taps, start..end, out, stride, &mut lines)?;
                }
                RestorationFilter::SelfGuided { set, weights } => {
                    self_guided::filter(&source, *set, *weights, start..end, out, stride, &mut scratch)?;
                }
            }
        }
        Ok(())
    })?;
    results.into_iter().collect()
}

impl<S: Sample> Source<S> {
    pub fn new(
        samples: &[S],
        stride: usize,
        width: usize,
        (above, below): (Option<[&[S]; 2]>, Option<[&[S]; 2]>),
        bit_depth: u8,
    ) -> Result<Self, OutOfMemory> {
        // There are 64 of them at most.
        let rows: Vec<&[S]> = samples.chunks(stride).map(|row| &row[..width]).collect();
        let (first, last) = (rows[0], rows[rows.len() - 1]);
        let above = above.map_or([first; MARGIN], |[a, b]| [a, a, b].map(|row| &row[..width]));
        let below = below.map_or([last; MARGIN], |[a, b]| [a, b, b].map(|row| &row[..width]));
        let mut copy = Vec::new();
        reserve(&mut copy, (width + 2 * MARGIN + PADDING) * (rows.len() + 2 * MARGIN))?;
        for row in above.iter().chain(&rows).chain(&below) {
            copy.extend_from_slice(&[row[0]; MARGIN]);
            copy.extend_from_slice(row);
            copy.extend_from_slice(&[row[width - 1]; MARGIN + PADDING]);
        }
        Ok(Self {
            samples: copy,
            stride: width + 2 * MARGIN + PADDING,
            bit_depth,
        })
    }

    /// Number of rows, without those around.
    pub fn height(&self) -> usize {
        self.samples.len() / self.stride - 2 * MARGIN
    }

    /// Returns a row, whose number starts `MARGIN` rows before the stripe, with `MARGIN` more columns on each side, and
    /// then `PADDING` ones.
    pub fn row(&self, row: usize, columns: &std::ops::Range<usize>) -> &[S] {
        &self.samples[row * self.stride + columns.start..][..columns.len() + 2 * MARGIN + PADDING]
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    impl<S: Sample> Source<S> {
        /// Returns a sample. The position starts `MARGIN` rows and columns before the stripe.
        pub fn sample(&self, row: usize, column: usize) -> i32 {
            self.samples[row * self.stride + column].into()
        }
    }

    /// Samples that look random. Many of them are at the ends of the range.
    pub fn noise<S: Sample>(count: usize, bit_depth: u8) -> Vec<S> {
        let mut state = 0x1234_5678u32;
        let mut sample = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            S::clip((state >> 8) as i32 % (3 << bit_depth) - (1 << bit_depth), bit_depth)
        };
        (0..count).map(|_| sample()).collect()
    }
}
