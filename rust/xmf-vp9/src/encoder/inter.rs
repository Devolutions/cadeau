//! Predicts blocks from the references, and finds the vectors that they can share with the blocks around them
//! (`vp9_reconinter.c`, `vp9_mvref_common.c`).

use super::block::{plane_block_size, ModeInfo};
use super::dsp::View;
use super::picture::{Picture, Plane};
use super::tile::{Motion, TileCoder};
use super::vector::allows_high_precision;
use crate::codec::frame::Mv;
use crate::codec::interpolate::interpolate;
use crate::codec::spec_tables::{MODE_2_COUNTER, MV_REF_BLOCKS};
use crate::codec::tables::{
    BORDERINPIXELS, COUNTER_TO_CONTEXT, INTERP_EXTEND, MV_BORDER, NUM_4X4_HIGH, NUM_4X4_WIDE, NUM_8X8_HIGH,
    NUM_8X8_WIDE,
};
use crate::view::rows_mut;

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

    fn motion(&self, distance: [i32; 2]) -> Motion {
        Motion {
            reference: self.mode.reference,
            distance,
            filter: distance
                .iter()
                .any(|component| component % 16 != 0)
                .then_some(self.mode.filter),
        }
    }

    /// Predicts planes of the current block with its vector and filter, unless they already have this prediction.
    pub fn predict_inter(&mut self, planes: impl Iterator<Item = usize>) {
        let reference: &Picture = self.frame.references[self.mode.reference as usize - 1];
        for plane in planes {
            let area = self.area(plane);
            let position = self.position(&area);
            let motion = Some(self.motion(position));
            if self.block.predicted[plane] == motion {
                continue;
            }
            self.block.predicted[plane] = motion;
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

    /// Takes the prediction that was made apart, with the vector and the filter of the block.
    pub fn accept_prediction(&mut self, planes: std::ops::Range<usize>) {
        for plane in planes {
            let area = self.area(plane);
            self.block.predicted[plane] = Some(self.motion(self.position(&area)));
            let out = &mut self.recon.planes[plane];
            let (origin, stride) = (out.at(area.x, area.y), out.stride);
            let rows = rows_mut(&mut out.data[origin..], stride, area.height);
            for (out, row) in rows.zip(self.worker.scratch.prediction[plane].chunks(64)) {
                out[..area.width].copy_from_slice(&row[..area.width]);
            }
        }
    }
}

fn predict(reference: &Plane, area: &Area, position: [i32; 2], filter: u8, out: &mut [u8], stride: usize) {
    let [row, column] = position;
    let x = area.x as isize + (column >> 4) as isize;
    let y = area.y as isize + (row >> 4) as isize;
    let from = |left, up| View::around(reference, x - left as isize, y - up as isize);
    let fractions = position.map(|component| component & 15);
    interpolate(from, fractions, filter, [area.width, area.height], 255, out, stride);
}
