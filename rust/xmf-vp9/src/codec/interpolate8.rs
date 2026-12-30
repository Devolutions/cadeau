//! Samples between those of a reference frame, for 8-bit samples.

use bytemuck::cast;
use wide::{i16x8, u16x8, u8x16};
use xmf_vp9_avx2::Avx2;

use super::interpolate::BILINEAR;
use super::interpolate_avx2::{Interpolation, TapPairs};
use super::spec_tables::SUBPEL_FILTERS;
use crate::lanes::{load_samples, Pairs};
use crate::view::{by_width, rows_mut, start_of, RowsMut, View};

/// Values of the samples of a row. A vector has the samples at the even positions of 16 of them, and the next one has the
/// others. This takes less time than to unpack them in their order.
type Line<const L: usize> = [i16x8; L];

/// Rows that are filtered across before they are filtered down.
const ROWS: usize = 16;

/// A filter with `N` taps.
trait Filter<const N: usize> {
    fn apply(&self, values: &[i16x8; N]) -> i16x8;
}

struct EightTaps(&'static [i16x8; 8]);

/// The taps of all the filters, each in all the lanes of a vector.
static TAPS: [[i16x8; 8]; 64] = {
    let mut taps = [[i16x8::ZERO; 8]; 64];
    let mut i = 0;
    while i < 64 * 8 {
        taps[i / 8][i % 8] = i16x8::new([SUBPEL_FILTERS[i]; 8]);
        i += 1;
    }
    taps
};

/// The taps in 8 bits. The ones without an offset do not fit, and are not used.
static NARROW_TAPS: [TapPairs; 64] = {
    let mut taps = [[[0; 4]; 4]; 64];
    let mut i = 0;
    while i < 64 * 8 {
        let tap = SUBPEL_FILTERS[i] as i8;
        assert!(i / 8 % 16 == 0 || tap as i16 == SUBPEL_FILTERS[i]);
        taps[i / 8][i % 8 / 2][i % 2] = tap as u8;
        taps[i / 8][i % 8 / 2][i % 2 + 2] = tap as u8;
        i += 1;
    }
    taps
};

impl EightTaps {
    fn new(filter: u8, fraction: i32) -> Self {
        EightTaps(&TAPS[usize::from(filter) * 16 + fraction as usize])
    }
}

impl Filter<8> for EightTaps {
    #[inline(always)]
    fn apply(&self, &[a, b, c, d, e, f, g, h]: &[i16x8; 8]) -> i16x8 {
        let taps = self.0;
        // Each half of the sum fits in 16 bits. Their total may not, but the limit then gives 255 too.
        let first = d * taps[3] + c * taps[2] + g * taps[6] + i16x8::splat(64);
        let last = e * taps[4] + f * taps[5] + b * taps[1] + (a * taps[0] + h * taps[7]);
        let sums: i16x8 = first.saturating_add(last) >> 7;
        sums.max(i16x8::ZERO)
    }
}

/// The bilinear filter, with the weight of the second sample.
struct TwoTaps(i16x8);

impl TwoTaps {
    fn new(fraction: i32) -> Self {
        TwoTaps(i16x8::splat(8 * fraction as i16))
    }
}

impl Filter<2> for TwoTaps {
    #[inline(always)]
    fn apply(&self, &[a, b]: &[i16x8; 2]) -> i16x8 {
        a + (((b - a) * self.0 + i16x8::splat(64)) >> 7)
    }
}

/// See [`interpolate`](super::interpolate::interpolate).
#[inline(always)]
pub fn interpolate<'a>(
    from: impl Fn(usize, usize) -> View<'a>,
    fractions: [i32; 2],
    filter: u8,
    [width, height]: [usize; 2],
    out: &mut [u8],
    stride: usize,
) {
    if fractions == [0, 0] {
        by_width!(width, copy_rows(from(0, 0), height, rows_mut(out, stride, height)));
    } else {
        interpolate_between(from, fractions, filter, [width, height], out, stride);
    }
}

/// The same between samples. This is not inlined, because it would make copies save the registers for vectors.
#[inline(never)]
fn interpolate_between<'a>(
    from: impl Fn(usize, usize) -> View<'a>,
    fractions: [i32; 2],
    filter: u8,
    [width, height]: [usize; 2],
    out: &mut [u8],
    stride: usize,
) {
    let Some(avx2) = Avx2::detect().filter(|_| filter != BILINEAR) else {
        return interpolate_with_short_vectors(from, fractions, filter, [width, height], out, stride);
    };
    let [down, across] =
        fractions.map(|fraction| (fraction != 0).then(|| &NARROW_TAPS[usize::from(filter) * 16 + fraction as usize]));
    let before = |taps: Option<_>| if taps.is_some() { 3 } else { 0 };
    let from = from(before(across), before(down));
    #[rustfmt::skip]
    Interpolation { from, down, across, width, height, out, stride }.run(avx2);
}

/// The same with vectors of 16 bytes.
#[inline(never)]
fn interpolate_with_short_vectors<'a>(
    from: impl Fn(usize, usize) -> View<'a>,
    fractions: [i32; 2],
    filter: u8,
    size: [usize; 2],
    out: &mut [u8],
    stride: usize,
) {
    let rows = |out| rows_mut(out, stride, size[1]);
    if filter == BILINEAR {
        filter_block::<2>(from, fractions, &fractions.map(TwoTaps::new), size, rows(out));
        return;
    }
    let filters = fractions.map(|fraction| EightTaps::new(filter, fraction));
    if size[0] == 4 && fractions[0] != 0 {
        if fractions[1] == 0 {
            filter_four_down::<false>(from(0, 3), &filters, size[1], rows(out));
        } else {
            filter_four_down::<true>(from(3, 3), &filters, size[1], rows(out));
        }
    } else {
        filter_block::<8>(from, fractions, &filters, size, rows(out));
    }
}

fn copy_rows<const W: usize>(samples: View<'_>, height: usize, out: RowsMut<'_, u8>) {
    for (out, row) in out.zip(samples.rows::<W>(height)) {
        out[..W].copy_from_slice(row);
    }
}

#[inline(always)]
fn filter_block<'a, const N: usize>(
    from: impl Fn(usize, usize) -> View<'a>,
    [row, column]: [i32; 2],
    [down, across]: &[impl Filter<N>; 2],
    [width, height]: [usize; 2],
    out: RowsMut<'_, u8>,
) {
    let before = N / 2 - 1;
    let samples = from(if column == 0 { 0 } else { before }, if row == 0 { 0 } else { before });
    /// Calls a function with the width, and the number of vectors for it.
    macro_rules! by_lines {
        ($function:ident | $narrow:ident($($argument:expr),*)) => {
            match width {
                4 => $narrow::<4, N>($($argument),*),
                8 => $narrow::<8, N>($($argument),*),
                16 => $function::<16, 2, N>($($argument),*),
                32 => $function::<32, 4, N>($($argument),*),
                _ => $function::<64, 8, N>($($argument),*),
            }
        };
    }
    if row == 0 {
        by_lines!(filter_rows | filter_narrow_rows(samples, across, height, out));
    } else if column == 0 {
        by_lines!(filter_columns | filter_narrow_columns(samples, down, height, out));
    } else {
        by_lines!(filter_both | filter_narrow_both(samples, [down, across], height, out));
    }
}

fn filter_rows<const W: usize, const L: usize, const N: usize>(
    samples: View<'_>,
    across: &impl Filter<N>,
    height: usize,
    out: RowsMut<'_, u8>,
) {
    for (y, out) in (0..height).zip(out) {
        let line: Line<L> = filter_row::<W, L, N>(&samples.samples[y * samples.stride..], across);
        store_line::<W, L>(&line, out);
    }
}

fn filter_columns<const W: usize, const L: usize, const N: usize>(
    samples: View<'_>,
    down: &impl Filter<N>,
    height: usize,
    out: RowsMut<'_, u8>,
) {
    filter_down::<W, L, N>(
        |y| load_line::<W, L>(&samples.samples[y * samples.stride..]),
        down,
        height,
        out,
    );
}

fn filter_both<const W: usize, const L: usize, const N: usize>(
    samples: View<'_>,
    [down, across]: [&impl Filter<N>; 2],
    height: usize,
    out: RowsMut<'_, u8>,
) {
    let line = |y: usize| filter_row::<W, L, N>(&samples.samples[y * samples.stride..], across);
    filter_down::<W, L, N>(line, down, height, out);
}

/// Filters down the rows that `line` gives.
#[inline(always)]
fn filter_down<const W: usize, const L: usize, const N: usize>(
    line: impl Fn(usize) -> Line<L>,
    down: &impl Filter<N>,
    height: usize,
    mut out: RowsMut<'_, u8>,
) {
    let mut lines = [[i16x8::ZERO; L]; ROWS + 7];
    for (y, out) in lines[..N - 1].iter_mut().enumerate() {
        *out = line(y);
    }
    for start in (0..height).step_by(ROWS) {
        let count = ROWS.min(height - start);
        for (y, out) in lines[N - 1..][..count].iter_mut().enumerate() {
            *out = line(start + N - 1 + y);
        }
        for (lines, out) in lines[..count + N - 1].windows(N).zip(&mut out) {
            let lines: &[Line<L>; N] = start_of(lines);
            let mut filtered = [i16x8::ZERO; L];
            for (i, filtered) in filtered.iter_mut().enumerate() {
                *filtered = down.apply(&std::array::from_fn(|row| lines[row][i]));
            }
            store_line::<W, L>(&filtered, out);
        }
        // The last lines are also above the next rows.
        lines.copy_within(count..count + N - 1, 0);
    }
}

/// Splits 16 samples into those at even positions and the others.
#[inline(always)]
fn split(samples: &[u8]) -> [i16x8; 2] {
    let samples: u16x8 = cast(u8x16::new(*start_of(samples)));
    [cast(samples & u16x8::splat(0xFF)), cast(samples >> 8)]
}

#[inline(always)]
fn load_line<const W: usize, const L: usize>(row: &[u8]) -> Line<L> {
    let mut line = [i16x8::ZERO; L];
    for (line, samples) in line.chunks_exact_mut(2).zip(row[..W].chunks_exact(16)) {
        line.copy_from_slice(&split(samples));
    }
    line
}

/// Filters 16 samples, which are those at even positions and the others. `samples_at` gives as many from a distance.
#[inline(always)]
fn filter_across<const N: usize>(samples_at: impl Fn(usize) -> [i16x8; 2], across: &impl Filter<N>) -> [i16x8; 2] {
    // Every second sample from each position. The last ones are there without the others after them.
    let mut samples = [i16x8::ZERO; 9];
    for start in (0..N).step_by(2) {
        [samples[start], samples[start + 1]] = samples_at(start);
    }
    samples[N] = samples_at(N - 1)[1];
    let from = |start: usize| start_of(&samples[start..]);
    [across.apply(from(0)), across.apply(from(1))]
}

/// Filters a row that has `N - 1` more samples than the output.
#[inline(always)]
fn filter_row<const W: usize, const L: usize, const N: usize>(row: &[u8], across: &impl Filter<N>) -> Line<L> {
    let row = &row[..W + N - 1];
    let mut line = [i16x8::ZERO; L];
    for (i, line) in line.chunks_exact_mut(2).enumerate() {
        let row = &row[16 * i..][..15 + N];
        line.copy_from_slice(&filter_across(|start| split(&row[start..]), across));
    }
    line
}

#[inline(always)]
fn join(line: &[i16x8]) -> u8x16 {
    cast(line[0] | (line[1] << 8))
}

#[inline(always)]
fn store_line<const W: usize, const L: usize>(line: &Line<L>, out: &mut [u8]) {
    for (out, line) in out[..W].chunks_exact_mut(16).zip(line.chunks_exact(2)) {
        out.copy_from_slice(join(line).as_array_ref());
    }
}

/// Calls a function with room for the rows of a narrow block of this height, with those around them. To clear more than
/// that would take time.
macro_rules! with_rows {
    ($height:expr, $function:ident::<$width:ident, $taps:ident>($($argument:expr),*)) => {
        if $height <= 8 {
            $function::<$width, $taps, 16>($($argument),*)
        } else {
            $function::<$width, $taps, 40>($($argument),*)
        }
    };
}

/// Filters across two rows of 8 samples or four rows of 4 samples from `y`. `last` is the last row that there is.
#[inline(always)]
fn filter_narrow_group<const W: usize, const N: usize>(
    samples: View<'_>,
    across: &impl Filter<N>,
    y: usize,
    last: usize,
) -> [i16x8; 2] {
    let row = |i: usize| &samples.samples[(y + i).min(last) * samples.stride..][..W + N - 1];
    if W == 8 {
        let rows = [row(0), row(1)];
        let samples_at = |start: usize| -> [u8; 16] { cast(rows.map(|row| *start_of::<8, _>(&row[start..]))) };
        filter_across(|start| split(&samples_at(start)), across)
    } else {
        let rows = [row(0), row(1), row(2), row(3)];
        let samples_at = |start: usize| -> [u8; 16] { cast(rows.map(|row| *start_of::<4, _>(&row[start..]))) };
        filter_across(|start| split(&samples_at(start)), across)
    }
}

fn filter_narrow_rows<const W: usize, const N: usize>(
    samples: View<'_>,
    across: &impl Filter<N>,
    height: usize,
    mut out: RowsMut<'_, u8>,
) {
    for y in (0..height).step_by(16 / W) {
        let filtered = join(&filter_narrow_group::<W, N>(samples, across, y, height - 1));
        for (row, out) in filtered.as_array_ref().chunks_exact(W).zip(&mut out) {
            out[..W].copy_from_slice(row);
        }
    }
}

fn filter_narrow_columns<const W: usize, const N: usize>(
    samples: View<'_>,
    down: &impl Filter<N>,
    height: usize,
    out: RowsMut<'_, u8>,
) {
    with_rows!(height, filter_narrow_columns_of::<W, N>(samples, down, height, out));
}

#[inline(always)]
fn filter_narrow_columns_of<const W: usize, const N: usize, const LINES: usize>(
    samples: View<'_>,
    down: &impl Filter<N>,
    height: usize,
    out: RowsMut<'_, u8>,
) {
    let row = |y: usize| &samples.samples[y * samples.stride..];
    let last = height + N - 2;
    let mut lines = [i16x8::ZERO; LINES];
    for (y, line) in lines[..=last].iter_mut().enumerate() {
        *line = load_samples::<W>(row(y));
    }
    filter_narrow_down::<W, N, LINES>(&lines, down, height, out);
}

fn filter_narrow_both<const W: usize, const N: usize>(
    samples: View<'_>,
    filters: [&impl Filter<N>; 2],
    height: usize,
    out: RowsMut<'_, u8>,
) {
    with_rows!(height, filter_narrow_both_of::<W, N>(samples, filters, height, out));
}

#[inline(always)]
fn filter_narrow_both_of<const W: usize, const N: usize, const LINES: usize>(
    samples: View<'_>,
    [down, across]: [&impl Filter<N>; 2],
    height: usize,
    out: RowsMut<'_, u8>,
) {
    let last = height + N - 2;
    let mut lines = [i16x8::ZERO; LINES];
    let rows = 16 / W;
    for (i, lines) in lines.chunks_exact_mut(rows).take(last / rows + 1).enumerate() {
        let filtered = filter_narrow_group::<W, N>(samples, across, rows * i, last);
        let filtered = Pairs::new(filtered[0], filtered[1]);
        let [a, b] = [filtered.first(), filtered.last()];
        if W == 8 {
            lines.copy_from_slice(&[a, b]);
        } else {
            // Two rows in each: the second one is the last half.
            lines.copy_from_slice(&[a, between(a, a), b, between(b, b)]);
        }
    }
    filter_narrow_down::<W, N, LINES>(&lines, down, height, out);
}

/// Filters down rows of `W` samples, one in each vector.
#[inline(always)]
fn filter_narrow_down<const W: usize, const N: usize, const LINES: usize>(
    lines: &[i16x8; LINES],
    down: &impl Filter<N>,
    height: usize,
    out: RowsMut<'_, u8>,
) {
    for (lines, out) in lines[..height + N - 1].windows(N).zip(out) {
        let filtered = down.apply(start_of(lines));
        out[..W].copy_from_slice(&u8x16::narrow_i16x8(filtered, filtered).as_array_ref()[..W]);
    }
}

/// Filters down a block of 4 columns, and before this across if `ACROSS`.
///
/// Many blocks have this size, as those of 8 columns have it in the chroma. The rows stay in registers, because an array
/// for all of them would take longer to write and to read than the filter.
fn filter_four_down<const ACROSS: bool>(
    samples: View<'_>,
    [down, across]: &[EightTaps; 2],
    height: usize,
    mut out: RowsMut<'_, u8>,
) {
    let last = height + 6;
    // Each vector has two rows. The second one of a pair starts one row after the first.
    let [mut a, mut c] = four_rows::<ACROSS>(samples, across, 0, last);
    let [mut e, mut g] = four_rows::<ACROSS>(samples, across, 4, last);
    let [mut b, mut d, mut f] = [between(a, c), between(c, e), between(e, g)];
    for y in (0..height).step_by(4) {
        let [i, k] = four_rows::<ACROSS>(samples, across, y + 8, last);
        let [h, j] = [between(g, i), between(i, k)];
        let first = down.apply(&[a, b, c, d, e, f, g, h]);
        let second = down.apply(&[c, d, e, f, g, h, i, j]);
        let filtered: [[u8; 4]; 4] = cast(u8x16::narrow_i16x8(first, second));
        for (row, out) in filtered.iter().zip(&mut out) {
            out[..4].copy_from_slice(row);
        }
        [a, b, c, d, e, f, g] = [e, f, g, h, i, j, k];
    }
}

/// The last row of a vector with two rows of 4 samples, and the first one of the next vector.
#[inline(always)]
fn between(above: i16x8, below: i16x8) -> i16x8 {
    let ([_, first], [second, _]): ([u64; 2], [u64; 2]) = (cast(above), cast(below));
    cast([first, second])
}

/// Four rows of 4 samples from `y`, two in each vector. `last` is the last row that there is.
#[inline(always)]
fn four_rows<const ACROSS: bool>(samples: View<'_>, across: &EightTaps, y: usize, last: usize) -> [i16x8; 2] {
    if ACROSS {
        let [even, odd] = filter_narrow_group::<4, 8>(samples, across, y, last);
        let filtered = Pairs::new(even, odd);
        [filtered.first(), filtered.last()]
    } else {
        let row = |y: usize| *start_of::<4, _>(&samples.samples[y.min(last) * samples.stride..]);
        let rows: u8x16 = cast([row(y), row(y + 1), row(y + 2), row(y + 3)]);
        [i16x8::from_u8x16_low(rows), i16x8::from_u8x16_high(rows)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::interpolate;

    /// All the filters, positions and sizes give the same samples as the simple version for more bits. The black and white
    /// samples reach the limits of the sums.
    #[test]
    fn matches_the_simple_version() {
        const STRIDE: usize = 80;
        const SIZES: [[usize; 2]; 11] = [
            [4, 4],
            [4, 8],
            [8, 4],
            [8, 8],
            [8, 16],
            [16, 8],
            [16, 32],
            [32, 16],
            [32, 64],
            [64, 32],
            [64, 64],
        ];
        let mut state = 1u32;
        let mut noise = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        };
        let gray: Vec<u8> = (0..STRIDE * 72).map(|_| noise()).collect();
        let extreme: Vec<u8> = gray.iter().map(|&sample| if sample < 128 { 0 } else { 255 }).collect();
        for samples in [gray, extreme] {
            let wide: Vec<u16> = samples.iter().map(|&sample| u16::from(sample)).collect();
            let start = |columns: usize, rows: usize| (3 - rows) * STRIDE + 3 - columns;
            for filter in 0..=BILINEAR {
                for position in 0..256 {
                    let fractions = [position / 16, position % 16];
                    // Each filter, and each position in one direction, comes with all the sizes.
                    let size = SIZES[position as usize % SIZES.len()];
                    let mut expected = vec![0; 64 * 64];
                    interpolate::interpolate(
                        |x, y| View::new(&wide[start(x, y)..], STRIDE),
                        fractions,
                        filter,
                        size,
                        255,
                        &mut expected,
                        64,
                    );
                    // Everything after the last sample that the filter needs is missing at the end of a plane.
                    let last = start(0, 0) + (size[1] + 3) * STRIDE + size[0] + 4;
                    for end in [samples.len(), last] {
                        let mut out = vec![0; 64 * 64];
                        interpolate(
                            |x, y| View::new(&samples[start(x, y)..end], STRIDE),
                            fractions,
                            filter,
                            size,
                            &mut out,
                            64,
                        );
                        assert!(
                            out.iter()
                                .zip(&expected)
                                .all(|(&sample, &expected)| u16::from(sample) == expected),
                            "filter {filter}, fractions {fractions:?}, size {size:?}, samples until {end}"
                        );
                    }
                }
            }
        }
    }

    /// The parts of the sum never go over 16 bits, whatever the samples.
    #[test]
    fn parts_of_the_sums_fit() {
        // The samples that are added together, and what the sum starts with: first for vectors of 16 lanes, then for AVX2.
        const PARTS: [(&[usize], i32); 4] = [
            (&[2, 3, 6], 64),
            (&[0, 1, 4, 5, 7], 0),
            (&[0, 1, 4, 5], 0),
            (&[2, 3, 6, 7], 0),
        ];
        for (i, taps) in SUBPEL_FILTERS.chunks_exact(8).enumerate() {
            for (part, first) in PARTS {
                let taps = part.iter().map(|&tap| i32::from(taps[tap]));
                let (low, high) = taps.fold((0, 0), |(low, high), tap| (low + tap.min(0), high + tap.max(0)));
                let (low, high) = (255 * low, 255 * high + first);
                assert!(
                    low >= i32::from(i16::MIN) && high <= i32::from(i16::MAX),
                    "filter {i}, samples {part:?}: from {low} to {high}"
                );
            }
        }
    }
}
