//! Filters a frame while it is decoded, one row of superblocks after the other.
//!
//! The samples go from the decoder to the filters in a small memory with some rows, which stays in the cache. This also
//! lets another thread do the filters. The last 8 rows are only done with the next ones, since the loop filter still
//! changes them.

use super::cdef::BlockRow;
use super::grids::{BlockGrids, EdgeCell};
use super::restoration::StripeEdges;
use super::{cdef, deblock};
use crate::block::FrameInfo;
use crate::memory::{copy, OutOfMemory};
use crate::picture::{resize_planes, Plane};
use crate::sample::Sample;

/// Rows of luma samples before the first one, for the filters.
const MARGIN: usize = 16;
/// Rows of luma samples that wait for the next ones.
const DELAY: usize = 8;

/// Some rows of a tile or of a frame between the prediction and the filters. They start with a superblock.
#[derive(Debug, Clone)]
pub struct RowBuffer<S> {
    pub planes: [Plane<S>; 3],
    pub grids: BlockGrids,
    /// The first row, in units of 4 luma samples.
    pub first_row: usize,
    /// Rows of luma samples that the planes have before it.
    pub margin: usize,
}

impl<S> Default for RowBuffer<S> {
    fn default() -> Self {
        Self {
            planes: [(); 3].map(|()| Plane {
                samples: Vec::new(),
                stride: 0,
                width: 0,
                height: 0,
            }),
            grids: BlockGrids::default(),
            first_row: 0,
            margin: 0,
        }
    }
}

impl<S: Sample> RowBuffer<S> {
    /// Prepares the memory for a whole tile. The sizes are in units of 4 luma samples.
    pub fn start_tile(&mut self, frame: &FrameInfo<'_>, rows: usize, columns: usize) -> Result<(), OutOfMemory> {
        self.resize(frame, (0, rows), columns, 0)
    }

    /// Prepares the memory for a row of superblocks of a frame, before the filters.
    pub fn start_superblocks(&mut self, frame: &FrameInfo<'_>, row: usize) -> Result<(), OutOfMemory> {
        let count = frame.superblock4().min(frame.rows - row);
        self.resize(frame, (row, count), frame.columns, MARGIN)
    }

    /// Copies the last line of each plane.
    pub fn save_last_line(&self, line: &mut [Vec<S>; 3]) -> Result<(), OutOfMemory> {
        for (plane, line) in self.planes.iter().zip(line) {
            let start = plane.samples.len() - plane.stride;
            copy(line, &plane.samples[start..])?;
        }
        Ok(())
    }

    /// Puts a line of each plane just before the first row.
    pub fn set_line_above(&mut self, frame: &FrameInfo<'_>, line: &[Vec<S>; 3]) {
        for (index, (plane, line)) in self.planes.iter_mut().zip(line).enumerate() {
            let y = frame.sequence.colour.shifts(index).1;
            let end = (self.margin >> y) * plane.stride;
            plane.samples[end - plane.stride..end].copy_from_slice(line);
        }
    }

    /// Copies the samples and the blocks of these rows from a whole frame.
    pub fn load(&mut self, frame: &FrameInfo<'_>, planes: &[Plane<S>; 3], grids: &BlockGrids) {
        for (index, (plane, source)) in self.planes.iter_mut().zip(planes).enumerate() {
            let y = frame.sequence.colour.shifts(index).1;
            if source.stride == 0 {
                continue;
            }
            let source = &source.samples[((self.first_row * 4) >> y) * source.stride..];
            let lines = plane.samples[(self.margin >> y) * plane.stride..].chunks_exact_mut(plane.stride);
            for (line, source) in lines.zip(source.chunks_exact(planes[index].stride)).take(plane.height) {
                line[..plane.width].copy_from_slice(&source[..plane.width]);
            }
        }
        self.grids.load(grids, self.first_row);
    }

    fn resize(
        &mut self,
        frame: &FrameInfo<'_>,
        (row, rows): (usize, usize),
        columns: usize,
        margin: usize,
    ) -> Result<(), OutOfMemory> {
        let (colour, side) = (&frame.sequence.colour, frame.superblock4());
        resize_planes(&mut self.planes, colour, side, (rows, columns), margin)?;
        self.grids.reset(frame, rows, columns)?;
        (self.first_row, self.margin) = (row, margin);
        Ok(())
    }
}

/// What the filters keep from the last rows of a buffer.
#[derive(Debug, Clone, Default)]
pub struct LastRows<S> {
    /// Samples of each plane, after the loop filter.
    samples: [Vec<S>; 3],
    pub edges: [Vec<EdgeCell>; 2],
    pub levels: Vec<[u8; 4]>,
    is_coded: Vec<bool>,
    cdef: Vec<u8>,
}

/// The filters of a frame that need its blocks: the loop filter and CDEF.
#[derive(Debug)]
pub struct RowFilter<'a, S> {
    frame: &'a FrameInfo<'a>,
    loop_filter: Option<deblock::LoopFilter>,
    has_cdef: bool,
    last: LastRows<S>,
    /// Samples from before CDEF, for the restoration.
    pub stripe_edges: [Option<StripeEdges<S>>; 3],
}

impl<'a, S: Sample> RowFilter<'a, S> {
    pub fn new(frame: &'a FrameInfo<'a>) -> Self {
        let header = frame.header;
        let colour = &frame.sequence.colour;
        let stripe_edges = [0, 1, 2].map(|plane| {
            let is_used = plane < colour.plane_count() && header.restoration.is_plane_used(plane);
            is_used.then(|| StripeEdges::new(header.size.height, colour.shifts(plane).1))
        });
        Self {
            frame,
            loop_filter: BlockGrids::uses_loop_filter(frame).then(|| deblock::LoopFilter::new(frame)),
            has_cdef: header.cdef.as_ref().is_some_and(cdef::has_effect),
            last: LastRows::default(),
            stripe_edges,
        }
    }

    /// Whether the frame has filters. Without them, it can be decoded to its own memory.
    pub fn is_used(&self) -> bool {
        self.loop_filter.is_some() || self.has_cdef || self.stripe_edges.iter().any(Option::is_some)
    }

    /// Filters the next rows, and writes to the frame those that are done.
    pub fn push(&mut self, rows: &mut RowBuffer<S>, out: &mut [Plane<S>; 3]) -> Result<(), OutOfMemory> {
        let frame = self.frame;
        let colour = &frame.sequence.colour;
        let is_first = rows.first_row == 0;
        let row_count = frame.superblock4().min(frame.rows - rows.first_row);
        let is_last = rows.first_row + row_count == frame.rows;

        if !is_first {
            for (plane, last) in rows.planes.iter_mut().zip(&self.last.samples) {
                plane.samples[..last.len()].copy_from_slice(last);
            }
        }
        if let Some(filter) = &self.loop_filter {
            filter.filter(frame, rows, &self.last);
        }

        // From the rows that were waiting to those that wait now. The rows are those after the margin.
        let start = if is_first { MARGIN } else { MARGIN - DELAY };
        let end = MARGIN + row_count * 4 - if is_last { 0 } else { DELAY };
        let frame_row = |row: usize| rows.first_row * 4 + row - MARGIN;
        for (index, (plane, out)) in rows.planes.iter().zip(out.iter_mut()).enumerate() {
            if index >= colour.plane_count() {
                break;
            }
            let y = colour.shifts(index).1;
            let lines = plane.samples[(start >> y) * plane.stride..].chunks_exact(plane.stride);
            let out_lines = out.samples[(frame_row(start) >> y) * out.stride..].chunks_exact_mut(out.stride);
            for (line, out) in lines.zip(out_lines).take((end - start) >> y) {
                out.copy_from_slice(&line[..out.len()]);
            }
            if let Some(edges) = &mut self.stripe_edges[index] {
                let lines = plane.samples[(start >> y) * plane.stride..].chunks_exact(plane.stride);
                let numbers = frame_row(start) >> y..frame_row(end) >> y;
                for (row, line) in numbers.zip(lines) {
                    edges.add(row, &line[..plane.width])?;
                }
            }
        }
        if let Some(params) = frame.header.cdef.as_ref().filter(|_| self.has_cdef) {
            for row in (start..end).step_by(8) {
                let blocks = match row.checked_sub(MARGIN) {
                    None => (&self.last.is_coded[..], &self.last.cdef[..]),
                    Some(row) => (rows.grids.is_coded.row(row / 8), rows.grids.cdef.row(row / 64)),
                };
                let place = BlockRow {
                    row,
                    frame_row: frame_row(row),
                    is_coded: blocks.0,
                    indices: blocks.1,
                };
                cdef::filter(frame, params, &rows.planes, &place, out);
            }
        }
        if !is_last {
            self.last.save(frame, rows, row_count * 4)?;
        }
        Ok(())
    }
}

impl<S: Sample> LastRows<S> {
    /// Copies the last rows of a buffer that has `row_count` rows of luma samples after its margin.
    fn save(&mut self, frame: &FrameInfo<'_>, rows: &RowBuffer<S>, row_count: usize) -> Result<(), OutOfMemory> {
        for (index, (plane, out)) in rows.planes.iter().zip(&mut self.samples).enumerate() {
            let y = frame.sequence.colour.shifts(index).1;
            let rows = row_count >> y..(row_count + MARGIN) >> y;
            copy(out, &plane.samples[rows.start * plane.stride..rows.end * plane.stride])?;
        }
        let grids = &rows.grids;
        for (grid, out) in grids.edges.iter().zip(&mut self.edges) {
            copy(out, grid.last_row())?;
        }
        copy(&mut self.levels, grids.levels.last_row())?;
        copy(&mut self.is_coded, grids.is_coded.last_row())?;
        copy(&mut self.cdef, grids.cdef.last_row())
    }
}
