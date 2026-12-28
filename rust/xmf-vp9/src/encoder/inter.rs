//! Predicts blocks from the references, and finds the vectors that they can share with the blocks around them
//! (`vp9_reconinter.c`, `vp9_mvref_common.c`).

use bytemuck::cast;
use wide::{i16x8, u16x8, u8x16};

use super::block::{plane_block_size, ModeInfo};
use super::dsp::{by_width, Rows, View};
use super::picture::{Picture, Plane};
use super::tile::TileCoder;
use super::vector::allows_high_precision;
use crate::codec::frame::Mv;
use crate::codec::spec_tables::{MODE_2_COUNTER, MV_REF_BLOCKS, SUBPEL_FILTERS};
use crate::codec::tables::{
    BORDERINPIXELS, COUNTER_TO_CONTEXT, INTERP_EXTEND, MV_BORDER, NUM_4X4_HIGH, NUM_4X4_WIDE, NUM_8X8_HIGH,
    NUM_8X8_WIDE,
};
use crate::lanes::load_samples;

/// Smallest and largest components of a vector.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub rows: [i32; 2],
    pub columns: [i32; 2],
}

impl Limits {
    #[inline]
    pub fn clamp(&self, vector: [i32; 2]) -> [i32; 2] {
        [
            vector[0].clamp(self.rows[0], self.rows[1]),
            vector[1].clamp(self.columns[0], self.columns[1]),
        ]
    }

    #[inline]
    pub fn contains(&self, [row, column]: [i32; 2]) -> bool {
        (self.rows[0]..=self.rows[1]).contains(&row) && (self.columns[0]..=self.columns[1]).contains(&column)
    }

    /// Moves the limits away from the middle.
    #[inline]
    pub fn extended(&self, by: i32) -> Self {
        Limits {
            rows: [self.rows[0] - by, self.rows[1] + by],
            columns: [self.columns[0] - by, self.columns[1] + by],
        }
    }

    fn clamp_vector(&self, vector: Mv) -> Mv {
        let [row, column] = self.clamp([i32::from(vector.row), i32::from(vector.col)]);
        Mv::new(row, column)
    }
}

/// The vectors around a block that point to one of the references.
#[derive(Clone, Copy, Debug, Default)]
pub struct Candidates {
    /// The nearest one, then the second one.
    pub vectors: [Mv; 2],
    pub mode_context: u8,
}

/// Collects two different vectors.
#[derive(Default)]
struct CandidateList {
    vectors: [Mv; 2],
    has_first: bool,
}

impl CandidateList {
    /// Returns whether the list is full.
    #[inline]
    fn add(&mut self, vector: Mv) -> bool {
        if !self.has_first {
            self.vectors[0] = vector;
            self.has_first = true;
            false
        } else if vector != self.vectors[0] {
            self.vectors[1] = vector;
            true
        } else {
            false
        }
    }
}

/// Rounds a vector towards zero to a quarter of a sample, if it cannot be more precise.
fn lower_precision(vector: Mv, high_precision: bool) -> Mv {
    if high_precision && allows_high_precision(vector) {
        return vector;
    }
    let round = |component: i16| component - component % 2;
    Mv {
        row: round(vector.row),
        col: round(vector.col),
    }
}

/// Position and size of the prediction of a plane of a block.
#[derive(Clone, Copy, Debug)]
struct Area {
    plane: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl TileCoder<'_> {
    /// Distance from the block to the edges of the frame, in eighths of a sample. It is less than zero for the sides
    /// that are outside.
    fn edges(&self) -> Limits {
        let size = usize::from(self.block.size);
        let before = |position: usize| -(position as i32 * 64);
        let after = |position: usize, blocks: u8, end: usize| (end as i32 - i32::from(blocks) - position as i32) * 64;
        Limits {
            rows: [
                before(self.block.row),
                after(self.block.row, NUM_8X8_HIGH[size], self.modes.rows),
            ],
            columns: [
                before(self.block.column),
                after(self.block.column, NUM_8X8_WIDE[size], self.modes.columns),
            ],
        }
    }

    /// Keeps a vector that comes from another block from pointing too far out of the frame.
    pub fn clamp_vector(&self, vector: Mv) -> Mv {
        self.edges()
            .extended((BORDERINPIXELS - INTERP_EXTEND) * 8)
            .clamp_vector(vector)
    }

    /// Finds the vectors around the current block for a reference.
    pub fn candidates(&self, reference: i8) -> Candidates {
        let offsets = &MV_REF_BLOCKS[usize::from(self.block.size) * 16..][..16];
        let at = |offset: &[i8]| {
            let row = self.block.row.checked_add_signed(isize::from(offset[0]))?;
            let column = self.block.column.checked_add_signed(isize::from(offset[1]))?;
            (row < self.modes.rows && self.columns.contains(&column)).then(|| self.modes.at(row, column))
        };
        let blocks = offsets.chunks_exact(2).filter_map(at);
        let counter: u8 = offsets
            .chunks_exact(2)
            .take(2)
            .filter_map(at)
            .map(|mode| MODE_2_COUNTER[usize::from(mode.mode)])
            .sum();
        let mut list = CandidateList::default();
        let is_full = blocks
            .clone()
            .filter(|mode| mode.reference == reference)
            .any(|mode| list.add(mode.mv));
        if !is_full {
            blocks
                .filter(|mode| mode.is_inter() && mode.reference != reference)
                .any(|mode| list.add(mode.mv));
        }
        self.finish_candidates(&list, counter)
    }

    /// Like [`candidates`](Self::candidates), but stops at the first vectors. Also tells whether they are all from
    /// blocks other than the two closest ones, or only one (`mv_refs_rt`).
    pub fn quick_candidates(&self, reference: i8) -> (Candidates, bool) {
        let offsets = &MV_REF_BLOCKS[usize::from(self.block.size) * 16..][..16];
        let at = |offset: &[i8]| {
            let row = self.block.row.checked_add_signed(isize::from(offset[0]))?;
            let column = self.block.column.checked_add_signed(isize::from(offset[1]))?;
            (row < self.modes.rows && self.columns.contains(&column)).then(|| self.modes.at(row, column))
        };
        let (closest, others) = offsets.split_at(4);
        let closest = closest.chunks_exact(2).filter_map(at);
        let others = others.chunks_exact(2).filter_map(at);
        let counter: u8 = closest.clone().map(|mode| MODE_2_COUNTER[usize::from(mode.mode)]).sum();
        let is_same = |mode: &&ModeInfo| mode.reference == reference;
        let mut list = CandidateList::default();
        let is_full = closest.clone().filter(is_same).any(|mode| list.add(mode.mv));
        if !list.has_first {
            if let Some(mode) = others.clone().find(is_same) {
                list.add(mode.mv);
            } else {
                closest
                    .chain(others)
                    .filter(|mode| mode.is_inter())
                    .any(|mode| list.add(mode.mv));
            }
        }
        (self.finish_candidates(&list, counter), !is_full)
    }

    fn finish_candidates(&self, list: &CandidateList, counter: u8) -> Candidates {
        let edges = self.edges().extended(MV_BORDER);
        let high_precision = self.frame.high_precision;
        Candidates {
            vectors: list
                .vectors
                .map(|vector| self.clamp_vector(lower_precision(edges.clamp_vector(vector), high_precision))),
            mode_context: COUNTER_TO_CONTEXT[usize::from(counter)],
        }
    }

    fn area(&self, plane: usize) -> Area {
        let size = usize::from(plane_block_size(self.block.size, plane));
        let (x, y) = self.block.origin(plane);
        Area {
            plane,
            x,
            y,
            width: 4 * usize::from(NUM_4X4_WIDE[size]),
            height: 4 * usize::from(NUM_4X4_HIGH[size]),
        }
    }

    /// Where the prediction of a plane starts in its reference, in sixteenths of a sample.
    fn position(&self, area: &Area) -> [i32; 2] {
        let scale = if area.plane == 0 { 2 } else { 1 };
        let edges = self.edges();
        let limit = |[before, after]: [i32; 2], len: usize| {
            let margin = (INTERP_EXTEND + len as i32) * 16;
            [before * scale - margin, after * scale + margin - 16]
        };
        Limits {
            rows: limit(edges.rows, area.height),
            columns: limit(edges.columns, area.width),
        }
        .clamp([i32::from(self.mode.mv.row) * scale, i32::from(self.mode.mv.col) * scale])
    }

    /// Predicts planes of the current block with its vector and filter.
    pub fn predict_inter(&mut self, planes: impl Iterator<Item = usize>) {
        let reference: &Picture = self.frame.references[self.mode.reference as usize - 1];
        for plane in planes {
            let area = self.area(plane);
            let position = self.position(&area);
            let out = &mut self.recon.planes[plane];
            let (origin, stride) = (out.at(area.x, area.y), out.stride);
            let out = &mut out.data[origin..];
            predict(&reference.planes[plane], &area, position, self.mode.filter, out, stride);
        }
    }

    /// Like [`predict_inter`](Self::predict_inter), but keeps the prediction apart from the frame.
    pub fn predict_apart(&mut self, planes: std::ops::Range<usize>) {
        let reference: &Picture = self.frame.references[self.mode.reference as usize - 1];
        for plane in planes {
            let area = self.area(plane);
            let position = self.position(&area);
            let out = &mut self.worker.scratch.prediction[plane];
            predict(&reference.planes[plane], &area, position, self.mode.filter, out, 64);
        }
    }

    /// Takes the prediction that was made apart.
    pub fn accept_prediction(&mut self, planes: std::ops::Range<usize>) {
        for plane in planes {
            let area = self.area(plane);
            let out = &mut self.recon.planes[plane];
            let (origin, stride) = (out.at(area.x, area.y), out.stride);
            let rows = out.data[origin..].chunks_mut(stride);
            for (out, row) in rows
                .zip(self.worker.scratch.prediction[plane].chunks(64))
                .take(area.height)
            {
                out[..area.width].copy_from_slice(&row[..area.width]);
            }
        }
    }
}

fn predict(reference: &Plane, area: &Area, position: [i32; 2], filter: u8, out: &mut [u8], stride: usize) {
    let [row, column] = position;
    let taps = |fraction: i32| -> [i16x8; 8] {
        let start = (usize::from(filter) * 16 + (fraction & 15) as usize) * 8;
        std::array::from_fn(|i| i16x8::splat(SUBPEL_FILTERS[start + i]))
    };
    let x = area.x as isize + (column >> 4) as isize;
    let y = area.y as isize + (row >> 4) as isize;
    let from = |left, up| View::around(reference, x - left, y - up);
    let height = area.height;
    let out = out.chunks_mut(stride).take(height);
    match (column & 15 != 0, row & 15 != 0) {
        (false, false) => by_width!(area.width, copy_rows(from(0, 0).rows(height), out)),
        (true, false) => by_width!(area.width, filter_rows(from(3, 0), &taps(column), out)),
        (false, true) => by_width!(area.width, filter_columns(from(0, 3).rows(height + 7), &taps(row), out)),
        (true, true) => {
            let (across, down) = (taps(column), taps(row));
            by_width!(area.width, filter_both(from(3, 3), [&across, &down], height, out));
        }
    }
}

/// Rows where a prediction goes.
type Output<'a> = std::iter::Take<std::slice::ChunksMut<'a, u8>>;

fn copy_rows<const W: usize>(rows: Rows<'_, W>, out: Output<'_>) {
    for (out, row) in out.zip(rows) {
        out[..W].copy_from_slice(row);
    }
}

/// Eight samples of a filtered row. The values are modulo 2^16 and have an offset, so that they are in order when they
/// are signed: no positive sum of a filter reaches 0xc000, and the negative ones are all above it.
const OFFSET: i16 = 0x4000;

/// Adds the products of eight rows of samples with the taps, and stores them, rounded.
#[inline(always)]
fn filter_line<const W: usize>(rows: [&[u8; W]; 8], taps: &[i16x8; 8], out: &mut [u8]) {
    let filter = |x: usize| {
        let mut sums = i16x8::splat(64 - OFFSET);
        for (row, &tap) in rows.iter().zip(taps) {
            sums += tap
                * if W < 8 {
                    load_samples::<4>(&row[..])
                } else {
                    load_samples::<8>(&row[x..])
                };
        }
        // Negative sums become zero.
        let sums: u16x8 = cast(sums.max(i16x8::splat(-OFFSET)) + i16x8::splat(OFFSET));
        cast::<u16x8, i16x8>(sums >> 7)
    };
    let out = &mut out[..W];
    if W < 16 {
        let samples = filter(0);
        out.copy_from_slice(&u8x16::narrow_i16x8(samples, samples).as_array_ref()[..W]);
    } else {
        for (i, out) in out.chunks_exact_mut(16).enumerate() {
            let samples = u8x16::narrow_i16x8(filter(16 * i), filter(16 * i + 8));
            out.copy_from_slice(samples.as_array_ref());
        }
    }
}

/// Filters a row that has seven more samples than the output.
#[inline(always)]
fn filter_row<const W: usize>(row: &[u8], taps: &[i16x8; 8], out: &mut [u8]) {
    let row = &row[..W + 7];
    let rows = std::array::from_fn(|i| row[i..i + W].try_into().expect("the slice has this length"));
    filter_line::<W>(rows, taps, out);
}

fn filter_rows<const W: usize>(samples: View<'_>, taps: &[i16x8; 8], out: Output<'_>) {
    for (y, out) in out.enumerate() {
        filter_row::<W>(&samples.samples[y * samples.stride..], taps, out);
    }
}

fn filter_columns<'a, const W: usize>(mut rows: impl Iterator<Item = &'a [u8; W]>, taps: &[i16x8; 8], out: Output<'_>) {
    let mut window: [&'a [u8; W]; 8] = [&[0; W]; 8];
    for (row, next) in window[1..].iter_mut().zip(&mut rows) {
        *row = next;
    }
    for (out, next) in out.zip(rows) {
        window.rotate_left(1);
        window[7] = next;
        filter_line::<W>(window, taps, out);
    }
}

fn filter_both<const W: usize>(samples: View<'_>, [across, down]: [&[i16x8; 8]; 2], height: usize, out: Output<'_>) {
    let mut lines = [[0; W]; 71];
    let lines = &mut lines[..height + 7];
    for (y, line) in lines.iter_mut().enumerate() {
        filter_row::<W>(&samples.samples[y * samples.stride..], across, line);
    }
    filter_columns::<W>(lines.iter(), down, out);
}
