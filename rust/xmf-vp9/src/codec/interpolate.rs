//! Samples between those of a reference frame, without scaling (`vpx_convolve.c`).

use wide::i16x8;

use super::sample::Sample;
use super::spec_tables::SUBPEL_FILTERS;
use crate::view::{by_width, Rows, View};

/// Predicts a block of `width` by `height` samples.
///
/// `from` gives the reference from some columns and rows before the block: the three before it, or none. A filter also
/// needs the four after it. `fractions` is the position between two rows, then between two columns, in sixteenths. `max`
/// is the largest sample.
#[inline(always)]
pub fn interpolate<'a, S: Sample>(
    from: impl Fn(usize, usize) -> View<'a, S>,
    [row, column]: [i32; 2],
    filter: u8,
    [width, height]: [usize; 2],
    max: i32,
    out: &mut [S],
    stride: usize,
) {
    let taps = |fraction: i32| -> [i16x8; 8] {
        let start = (usize::from(filter) * 16 + fraction as usize) * 8;
        std::array::from_fn(|i| i16x8::splat(SUBPEL_FILTERS[start + i]))
    };
    let out = out.chunks_mut(stride).take(height);
    match (column != 0, row != 0) {
        (false, false) => by_width!(width, copy_rows::<_, S>(from(0, 0).rows(height), out)),
        (true, false) => by_width!(width, filter_rows::<_, S>(from(3, 0), &taps(column), max, out)),
        (false, true) => {
            let rows = from(0, 3);
            by_width!(
                width,
                filter_columns::<_, S>(rows.rows(height + 7), &taps(row), max, out)
            );
        }
        (true, true) => {
            let (across, down) = (taps(column), taps(row));
            by_width!(
                width,
                filter_both::<_, S>(from(3, 3), [&across, &down], max, height, out)
            );
        }
    }
}

/// Rows where a prediction goes.
type Output<'a, S> = std::iter::Take<std::slice::ChunksMut<'a, S>>;

fn copy_rows<const W: usize, S: Sample>(rows: Rows<'_, W, S>, out: Output<'_, S>) {
    for (out, row) in out.zip(rows) {
        out[..W].copy_from_slice(row);
    }
}

/// Filters a row that has seven more samples than the output.
#[inline(always)]
fn filter_row<const W: usize, S: Sample>(row: &[S], taps: &[i16x8; 8], max: i32, out: &mut [S]) {
    let row = &row[..W + 7];
    let rows = std::array::from_fn(|i| row[i..i + W].try_into().expect("the slice has this length"));
    S::filter_line::<W>(rows, taps, max, out);
}

fn filter_rows<const W: usize, S: Sample>(samples: View<'_, S>, taps: &[i16x8; 8], max: i32, out: Output<'_, S>) {
    for (y, out) in out.enumerate() {
        filter_row::<W, S>(&samples.samples[y * samples.stride..], taps, max, out);
    }
}

fn filter_columns<'a, const W: usize, S: Sample>(
    mut rows: impl Iterator<Item = &'a [S; W]>,
    taps: &[i16x8; 8],
    max: i32,
    out: Output<'_, S>,
) {
    let mut window: [&'a [S; W]; 8] = [rows.next().expect("there are eight rows or more"); 8];
    for (row, next) in window[2..].iter_mut().zip(&mut rows) {
        *row = next;
    }
    for (out, next) in out.zip(rows) {
        window.rotate_left(1);
        window[7] = next;
        S::filter_line::<W>(window, taps, max, out);
    }
}

fn filter_both<const W: usize, S: Sample>(
    samples: View<'_, S>,
    [across, down]: [&[i16x8; 8]; 2],
    max: i32,
    height: usize,
    out: Output<'_, S>,
) {
    let mut lines = [[S::default(); W]; 71];
    let lines = &mut lines[..height + 7];
    for (y, line) in lines.iter_mut().enumerate() {
        filter_row::<W, S>(&samples.samples[y * samples.stride..], across, max, line);
    }
    filter_columns::<W, S>(lines.iter(), down, max, out);
}
