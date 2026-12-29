//! Samples between those of a reference frame, without scaling (`vpx_convolve.c`).

use super::sample::Sample;
use super::spec_tables::SUBPEL_FILTERS;
use crate::view::{by_width, rows_mut, Rows, RowsMut, View};

/// The filter that only takes two samples.
pub const BILINEAR: u8 = 3;

/// The taps of a filter for a position between two samples, in sixteenths.
pub fn taps_of(filter: u8, fraction: i32) -> [i16; 8] {
    let start = (usize::from(filter) * 16 + fraction as usize) * 8;
    SUBPEL_FILTERS[start..start + 8]
        .try_into()
        .expect("the slice has this length")
}

/// Predicts a block of `width` by `height` samples.
///
/// `from` gives the reference from some columns and rows before the block: the three before it, or none. A filter also
/// needs the four after it. `fractions` is the position between two rows, then between two columns, in sixteenths. `max`
/// is the largest sample.
#[inline(always)]
pub fn interpolate<'a>(
    from: impl Fn(usize, usize) -> View<'a, u16>,
    [row, column]: [i32; 2],
    filter: u8,
    [width, height]: [usize; 2],
    max: i32,
    out: &mut [u16],
    stride: usize,
) {
    let out = rows_mut(out, stride, height);
    let (across, down) = (&taps_of(filter, column), &taps_of(filter, row));
    match (column != 0, row != 0) {
        (false, false) => by_width!(width, copy_rows(from(0, 0).rows(height), out)),
        (true, false) => by_width!(width, filter_rows(from(3, 0), across, max, out)),
        (false, true) => {
            let rows = from(0, 3);
            by_width!(width, filter_columns(rows.rows(height + 7), down, max, out));
        }
        (true, true) => by_width!(width, filter_both(from(3, 3), [across, down], max, height, out)),
    }
}

fn copy_rows<const W: usize>(rows: Rows<'_, W, u16>, out: RowsMut<'_, u16>) {
    for (out, row) in out.zip(rows) {
        out[..W].copy_from_slice(row);
    }
}

/// Adds the products of eight rows of samples with the taps, and stores them, rounded.
#[inline(always)]
fn filter_line<const W: usize>(rows: [&[u16; W]; 8], taps: &[i16; 8], max: i32, out: &mut [u16]) {
    let mut sums = [64; W];
    for (row, &tap) in rows.iter().zip(taps) {
        for (sum, &sample) in sums.iter_mut().zip(row.iter()) {
            *sum += i32::from(tap) * i32::from(sample);
        }
    }
    for (out, sum) in out[..W].iter_mut().zip(sums) {
        *out = u16::clip(sum >> 7, max);
    }
}

/// Filters a row that has seven more samples than the output.
#[inline(always)]
fn filter_row<const W: usize>(row: &[u16], taps: &[i16; 8], max: i32, out: &mut [u16]) {
    let row = &row[..W + 7];
    let rows = std::array::from_fn(|i| row[i..i + W].try_into().expect("the slice has this length"));
    filter_line::<W>(rows, taps, max, out);
}

fn filter_rows<const W: usize>(samples: View<'_, u16>, taps: &[i16; 8], max: i32, out: RowsMut<'_, u16>) {
    for (y, out) in out.enumerate() {
        filter_row::<W>(&samples.samples[y * samples.stride..], taps, max, out);
    }
}

fn filter_columns<'a, const W: usize>(
    mut rows: impl Iterator<Item = &'a [u16; W]>,
    taps: &[i16; 8],
    max: i32,
    out: RowsMut<'_, u16>,
) {
    let mut window: [&'a [u16; W]; 8] = [rows.next().expect("there are eight rows or more"); 8];
    for (row, next) in window[2..].iter_mut().zip(&mut rows) {
        *row = next;
    }
    for (out, next) in out.zip(rows) {
        window.rotate_left(1);
        window[7] = next;
        filter_line::<W>(window, taps, max, out);
    }
}

fn filter_both<const W: usize>(
    samples: View<'_, u16>,
    [across, down]: [&[i16; 8]; 2],
    max: i32,
    height: usize,
    out: RowsMut<'_, u16>,
) {
    let mut lines = [[0; W]; 71];
    let lines = &mut lines[..height + 7];
    for (y, line) in lines.iter_mut().enumerate() {
        filter_row::<W>(&samples.samples[y * samples.stride..], across, max, line);
    }
    filter_columns::<W>(lines.iter(), down, max, out);
}
