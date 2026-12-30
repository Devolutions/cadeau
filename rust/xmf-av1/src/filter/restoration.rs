//! Loop restoration: section 7.17 of the specification.
//!
//! It works in place, in stripes of 64 rows of luma samples. A stripe does not use the result of the others: around it,
//! the samples are those from before CDEF, and [`StripeEdges`] has them.

use super::round_up;
use super::superres::Scaler;
use crate::block::RestorationFilter;
use crate::picture::{Grid, Plane};
use crate::sample::Sample;
use crate::threads::run_jobs;

/// Rows of luma samples in a stripe. The first one has 8 less.
const STRIPE: usize = 64;
const STRIPE_OFFSET: usize = 8;
/// Samples that the filters read on each side of a sample.
const MARGIN: usize = 3;
/// Rows that are kept on each side of the ends of the stripes.
const EDGE_ROWS: usize = 2;

const FILTER_BITS: u32 = 7;
/// `SGRPROJ_RST_BITS`, `SGRPROJ_PRJ_BITS`, `SGRPROJ_MTABLE_BITS`, `SGRPROJ_SGR_BITS` and `SGRPROJ_RECIP_BITS`
const RESTORED_BITS: u32 = 4;
const WEIGHT_BITS: u32 = 7;
const STRENGTH_BITS: u32 = 20;
const SHARE_BITS: u32 = 8;
const RECIPROCAL_BITS: u32 = 12;

/// `Sgr_Params`: radius and `eps` of both filters.
const SELF_GUIDED: [[(usize, u32); 2]; 16] = [
    [(2, 12), (1, 4)],
    [(2, 15), (1, 6)],
    [(2, 18), (1, 8)],
    [(2, 21), (1, 9)],
    [(2, 24), (1, 10)],
    [(2, 29), (1, 11)],
    [(2, 36), (1, 12)],
    [(2, 45), (1, 13)],
    [(2, 56), (1, 14)],
    [(2, 68), (1, 15)],
    [(0, 0), (1, 5)],
    [(0, 0), (1, 8)],
    [(0, 0), (1, 11)],
    [(0, 0), (1, 14)],
    [(2, 30), (0, 0)],
    [(2, 75), (0, 0)],
];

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
    pub fn add(&mut self, row: usize, samples: &[S]) {
        // Whether the row is near the start of a stripe that is in the frame, but not the first one.
        let is_needed = |row: usize| {
            let position = row + EDGE_ROWS + (STRIPE_OFFSET >> self.shift);
            let (stripe, distance) = (position / (STRIPE >> self.shift), position % (STRIPE >> self.shift));
            stripe > 0 && distance < 2 * EDGE_ROWS && stripe_start(stripe, self.shift) < self.height
        };
        if row >= self.height {
            return;
        }
        // The last row is repeated.
        let count = if row + 1 == self.height { EDGE_ROWS } else { 1 };
        for _ in (row..row + count).filter(|row| is_needed(*row)) {
            self.rows.samples.extend_from_slice(samples);
            self.rows.height += 1;
        }
        (self.rows.stride, self.rows.width) = (samples.len(), samples.len());
    }

    pub fn scale(&self, scaler: &Scaler, bit_depth: u8) -> Self {
        Self {
            rows: scaler.scale(&self.rows, self.rows.height, bit_depth),
            ..*self
        }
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
struct Source<S> {
    samples: Vec<S>,
    stride: usize,
    bit_depth: u8,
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
) {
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
        stripes.push((stripe, samples));
    }

    run_jobs(threads, stripes, |(stripe, samples)| {
        // All rows of a stripe are in the same unit.
        let unit_row = ((stripe * STRIPE) >> shift >> unit_log2).min(filters.rows() - 1);
        let filters = filters.row(unit_row);
        if filters.iter().all(|filter| *filter == RestorationFilter::None) {
            return;
        }
        let source = Source::new(samples, stride, width, edges.around(stripe), bit_depth);
        let mut scratch = Scratch::default();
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
                RestorationFilter::Wiener(taps) => wiener(&source, taps, start..end, out, stride),
                RestorationFilter::SelfGuided { set, weights } => {
                    let params = &SELF_GUIDED[usize::from(*set)];
                    self_guided(&source, params, *weights, start..end, out, stride, &mut scratch);
                }
            }
        }
    });
}

impl<S: Sample> Source<S> {
    fn new(
        samples: &[S],
        stride: usize,
        width: usize,
        (above, below): (Option<[&[S]; 2]>, Option<[&[S]; 2]>),
        bit_depth: u8,
    ) -> Self {
        let rows: Vec<&[S]> = samples.chunks(stride).map(|row| &row[..width]).collect();
        let (first, last) = (rows[0], rows[rows.len() - 1]);
        let above = above.map_or([first; MARGIN], |[a, b]| [a, a, b].map(|row| &row[..width]));
        let below = below.map_or([last; MARGIN], |[a, b]| [a, b, b].map(|row| &row[..width]));
        let mut copy = Vec::with_capacity((width + 2 * MARGIN) * (rows.len() + 2 * MARGIN));
        for row in above.iter().chain(&rows).chain(&below) {
            copy.extend_from_slice(&[row[0]; MARGIN]);
            copy.extend_from_slice(row);
            copy.extend_from_slice(&[row[width - 1]; MARGIN]);
        }
        Self {
            samples: copy,
            stride: width + 2 * MARGIN,
            bit_depth,
        }
    }

    /// Number of rows, without those around.
    fn height(&self) -> usize {
        self.samples.len() / self.stride - 2 * MARGIN
    }

    /// Returns a row, whose number starts `MARGIN` rows before the stripe, with `MARGIN` more columns on each side.
    fn row(&self, row: usize, columns: &std::ops::Range<usize>) -> &[S] {
        &self.samples[row * self.stride + columns.start..][..columns.len() + 2 * MARGIN]
    }
}

/// Wiener filter process
fn wiener<S: Sample>(
    source: &Source<S>,
    taps: &[[i8; 3]; 2],
    columns: std::ops::Range<usize>,
    out: &mut [S],
    stride: usize,
) {
    const TAPS: usize = 7;
    /// `InterRound0` and `InterRound1`
    const ROUND: [u32; 2] = [3, 11];

    let bit_depth = source.bit_depth;
    let [vertical, horizontal] = taps.map(|[a, b, c]| {
        let [a, b, c] = [a, b, c].map(i32::from);
        [a, b, c, (1 << FILTER_BITS) - 2 * (a + b + c), c, b, a]
    });
    let width = columns.len();
    let offset = 1 << (u32::from(bit_depth) + FILTER_BITS - ROUND[0] - 1);
    let limit = (1 << (u32::from(bit_depth) + 1 + FILTER_BITS - ROUND[0])) - 1;
    let mut lines = vec![0i16; width * (source.height() + 2 * MARGIN)];
    for (row, line) in lines.chunks_exact_mut(width).enumerate() {
        for (value, samples) in line.iter_mut().zip(source.row(row, &columns).windows(TAPS)) {
            let sum: i32 = samples
                .iter()
                .zip(horizontal)
                .map(|(sample, tap)| (*sample).into() * tap)
                .sum();
            *value = ((sum + (1 << (ROUND[0] - 1))) >> ROUND[0]).clamp(-offset, limit - offset) as i16;
        }
    }
    for (row, out) in out.chunks_mut(stride).take(source.height()).enumerate() {
        let lines: [&[i16]; TAPS] = std::array::from_fn(|tap| &lines[(row + tap) * width..][..width]);
        for (column, out) in out[..width].iter_mut().enumerate() {
            let sum: i32 = lines
                .iter()
                .zip(vertical)
                .map(|(line, tap)| i32::from(line[column]) * tap)
                .sum();
            *out = S::clip((sum + (1 << (ROUND[1] - 1))) >> ROUND[1], bit_depth);
        }
    }
}

/// Memory for the self guided filter.
#[derive(Debug, Default)]
struct Scratch {
    /// `A` and `B`, with one more row and column on each side.
    shares: Vec<i32>,
    means: Vec<i32>,
    /// `flt0` and `flt1`
    filtered: [Vec<i32>; 2],
    /// Sums of columns: of the squares, and of the samples.
    squares: Vec<u32>,
    sums: Vec<u32>,
}

/// Self guided filter process
fn self_guided<S: Sample>(
    source: &Source<S>,
    params: &[(usize, u32); 2],
    weights: [i8; 2],
    columns: std::ops::Range<usize>,
    out: &mut [S],
    stride: usize,
    scratch: &mut Scratch,
) {
    for (pass, (radius, strength)) in params.iter().enumerate() {
        if *radius > 0 {
            box_filter(source, pass, *radius, *strength, &columns, scratch);
        }
    }
    let width = columns.len();
    let [w0, w1] = weights.map(i32::from);
    let w2 = (1 << WEIGHT_BITS) - w0 - w1;
    let [first, second] = &scratch.filtered;
    for (row, out) in out.chunks_mut(stride).take(source.height()).enumerate() {
        let samples = &source.row(row + MARGIN, &columns)[MARGIN..];
        for (column, (out, sample)) in out[..width].iter_mut().zip(samples).enumerate() {
            let sample = (*sample).into() << RESTORED_BITS;
            let position = row * width + column;
            let first = if params[0].0 > 0 { first[position] } else { sample };
            let second = if params[1].0 > 0 { second[position] } else { sample };
            let sum = w1 * sample + w0 * first + w2 * second;
            let bits = RESTORED_BITS + WEIGHT_BITS;
            *out = S::clip((sum + (1 << (bits - 1))) >> bits, source.bit_depth);
        }
    }
}

/// Box filter process
fn box_filter<S: Sample>(
    source: &Source<S>,
    pass: usize,
    radius: usize,
    strength: u32,
    columns: &std::ops::Range<usize>,
    scratch: &mut Scratch,
) {
    let side = 2 * radius + 1;
    let count = (side * side) as u32;
    let scale = {
        let divisor = count * count * strength;
        ((1 << STRENGTH_BITS) + divisor / 2) / divisor
    };
    let reciprocal = ((1 << RECIPROCAL_BITS) + count / 2) / count;
    let depth_bits = u32::from(source.bit_depth - 8);
    let round = |value: u32, bits: u32| (value + ((1 << bits) >> 1)) >> bits;

    let width = columns.len();
    let height = source.height();
    let line_len = width + 2;
    scratch.shares.resize(line_len * (height + 2), 0);
    scratch.means.resize(line_len * (height + 2), 0);
    // The first pass only uses one row out of two.
    for line in (0..height + 2).step_by(if pass == 0 { 2 } else { 1 }) {
        // Row 0 is just before the stripe.
        let first = line + MARGIN - 1 - radius;
        scratch.squares.clear();
        scratch.squares.resize(width + 2 * MARGIN, 0);
        scratch.sums.clear();
        scratch.sums.resize(width + 2 * MARGIN, 0);
        for row in first..first + side {
            let samples = source.row(row, columns).iter();
            for ((square, sum), sample) in scratch.squares.iter_mut().zip(&mut scratch.sums).zip(samples) {
                let sample = (*sample).into() as u32;
                *square += sample * sample;
                *sum += sample;
            }
        }
        let shares = &mut scratch.shares[line * line_len..][..line_len];
        let means = &mut scratch.means[line * line_len..][..line_len];
        let start = MARGIN - 1 - radius;
        let squares = scratch.squares[start..].windows(side);
        let sums = scratch.sums[start..].windows(side);
        for ((share, mean), (squares, sums)) in shares.iter_mut().zip(means).zip(squares.zip(sums)) {
            let sum: u32 = sums.iter().sum();
            let squares = round(squares.iter().sum(), 2 * depth_bits);
            let scaled_sum = round(sum, depth_bits);
            let variance = (squares * count).saturating_sub(scaled_sum * scaled_sum);
            let z = round(variance * scale, STRENGTH_BITS);
            let value = match z {
                0 => 1,
                1..=254 => ((z << SHARE_BITS) + z / 2) / (z + 1),
                _ => 256,
            };
            *share = value as i32;
            *mean = round(((1 << SHARE_BITS) - value) * sum * reciprocal, RECIPROCAL_BITS) as i32;
        }
    }

    let filtered = &mut scratch.filtered[pass];
    filtered.resize(width * height, 0);
    for (row, out) in filtered.chunks_exact_mut(width).enumerate() {
        let samples = &source.row(row + MARGIN, columns)[MARGIN..];
        let [shares, means] = [&scratch.shares, &scratch.means].map(|values| -> [&[i32]; 3] {
            std::array::from_fn(|line| &values[(row + line) * line_len..][..line_len])
        });
        let weighted = |rows: &[&[i32]; 3], column: usize| -> i32 {
            let cross =
                |row: &[i32], middle: i32, side: i32| row[column + 1] * middle + (row[column] + row[column + 2]) * side;
            if pass > 0 {
                cross(rows[0], 4, 3) + cross(rows[1], 4, 4) + cross(rows[2], 4, 3)
            } else if row % 2 == 0 {
                cross(rows[0], 6, 5) + cross(rows[2], 6, 5)
            } else {
                cross(rows[1], 6, 5)
            }
        };
        let shift = if pass == 0 && row % 2 == 1 { 4 } else { 5 } + SHARE_BITS - RESTORED_BITS;
        for (column, (out, sample)) in out.iter_mut().zip(samples).enumerate() {
            let value = weighted(&shares, column) * (*sample).into() + weighted(&means, column);
            *out = (value + (1 << (shift - 1))) >> shift;
        }
    }
}
