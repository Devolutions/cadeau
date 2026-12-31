//! Filters of a whole frame, after its tiles: sections 7.14 to 7.18 of the specification.

mod cdef;
mod cdef_block;
mod deblock;
pub mod grain;
mod grids;
pub mod restoration;
mod rows;
mod self_guided;
pub mod superres;
mod wiener;

use wide::i16x8;

use crate::block::{unit_counts, FrameInfo, RestorationFilter, RestorationUnit};
use crate::memory::OutOfMemory;
use crate::picture::{Grid, Plane};
use crate::sample::Sample;
pub use grids::{BlockGrids, EdgeCell};
use restoration::StripeEdges;
pub use rows::{RowBuffer, RowFilter};

/// Filters a frame that will be a reference. At the end, the planes have the size to show.
///
/// The planes must have samples until the end of the last blocks of 8x8.
pub fn filter_frame<S: Sample>(
    frame: &FrameInfo<'_>,
    planes: &mut [Plane<S>; 3],
    grids: &BlockGrids,
    units: &[RestorationUnit],
    threads: usize,
) -> Result<(), OutOfMemory> {
    let mut filter = RowFilter::new(frame);
    if filter.is_used() {
        let mut rows = RowBuffer::default();
        for row in (0..frame.rows).step_by(frame.superblock4()) {
            rows.start_superblocks(frame, row)?;
            rows.load(frame, planes, grids);
            filter.push(&mut rows, planes)?;
        }
    }
    finish_frame(frame, planes, filter.stripe_edges, units, threads)
}

/// Does the filters that come after the loop filter and CDEF.
pub fn finish_frame<S: Sample>(
    frame: &FrameInfo<'_>,
    planes: &mut [Plane<S>; 3],
    edges: [Option<StripeEdges<S>>; 3],
    units: &[RestorationUnit],
    threads: usize,
) -> Result<(), OutOfMemory> {
    let colour = &frame.sequence.colour;
    let header = frame.header;
    let size = &header.size;
    for (index, (plane, mut edges)) in planes.iter_mut().zip(edges).enumerate().take(colour.plane_count()) {
        let (x, y) = colour.shifts(index);
        let (coded_width, width) = (round_up(size.width, x), round_up(size.upscaled_width, x));
        let height = round_up(size.height, y);
        if size.has_superres() {
            let scaler = superres::Scaler::new(coded_width, width, (frame.columns * 4) >> x);
            *plane = scaler.scale(plane, height, colour.bit_depth)?;
            edges = edges.map(|edges| edges.scale(&scaler, colour.bit_depth)).transpose()?;
        }
        (plane.width, plane.height) = (width, height);
        if let Some(edges) = edges {
            let counts = unit_counts(frame, index);
            let mut filters = Grid::new(counts.0, counts.1, RestorationFilter::None)?;
            for unit in units.iter().filter(|unit| usize::from(unit.plane) == index) {
                filters.fill((unit.row.into(), unit.column.into()), (1, 1), unit.filter);
            }
            let unit_log2 = header.restoration.unit_log2[index];
            restoration::filter(plane, &edges, &filters, unit_log2, y, colour.bit_depth, threads)?;
        }
    }
    Ok(())
}

/// Writes a row of samples. `values` returns a group of eight, and limits do not matter.
#[inline(always)]
fn store_row<S: Sample>(out: &mut [S], bit_depth: u8, values: impl Fn(usize) -> i16x8) {
    let whole_groups = out.len() / 8;
    let mut groups = out.chunks_exact_mut(8);
    for (group, out) in (&mut groups).enumerate() {
        S::store_clipped::<8>(values(group), bit_depth, out);
    }
    let rest = groups.into_remainder();
    if !rest.is_empty() {
        let mut last = [S::default(); 8];
        S::store_clipped::<8>(values(whole_groups), bit_depth, &mut last);
        rest.copy_from_slice(&last[..rest.len()]);
    }
}

fn round_up(size: u32, shift: u32) -> usize {
    ((size + (1 << shift >> 1)) >> shift) as usize
}
