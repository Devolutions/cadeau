//! Filters of a whole frame, after its tiles: sections 7.14 to 7.18 of the specification.

pub mod cdef;
pub mod deblock;
pub mod grain;
mod grids;
pub mod restoration;
pub mod superres;

use crate::block::{unit_counts, FrameInfo, RestorationFilter, RestorationUnit};

use crate::picture::{Grid, Plane};
use crate::sample::Sample;
pub use grids::{BlockGrids, EdgeCell};
use restoration::StripeEdges;

/// Filters a frame that will be a reference. At the end, the planes have the size to show.
///
/// The planes must have samples until the end of the last blocks of 8x8.
pub fn filter_frame<S: Sample>(
    frame: &FrameInfo<'_>,
    planes: &mut [Plane<S>; 3],
    grids: &BlockGrids,
    units: &[RestorationUnit],
    threads: usize,
) {
    let colour = &frame.sequence.colour;
    let header = frame.header;
    let size = &header.size;
    let planes = &mut planes[..colour.plane_count()];

    if grids.has_loop_filter() {
        deblock::filter(frame, planes, grids, threads);
    }
    // The restoration uses samples from before CDEF, but after the super-resolution.
    let edges: Vec<_> = planes
        .iter()
        .enumerate()
        .map(|(index, plane)| {
            header.restoration.is_plane_used(index).then(|| {
                let shift = colour.shifts(index).1;
                StripeEdges::new(plane, round_up(size.height, shift), shift)
            })
        })
        .collect();
    if let Some(params) = &header.cdef {
        cdef::filter(frame, params, planes, grids, threads);
    }

    for (index, (plane, mut edges)) in planes.iter_mut().zip(edges).enumerate() {
        let (x, y) = colour.shifts(index);
        let (coded_width, width) = (round_up(size.width, x), round_up(size.upscaled_width, x));
        let height = round_up(size.height, y);
        if size.has_superres() {
            let scaler = superres::Scaler::new(coded_width, width, (frame.columns * 4) >> x);
            *plane = scaler.scale(plane, height, colour.bit_depth);
            edges = edges.map(|edges| edges.scale(&scaler, colour.bit_depth));
        }
        (plane.width, plane.height) = (width, height);
        if let Some(edges) = edges {
            let counts = unit_counts(frame, index);
            let mut filters = Grid::new(counts.0, counts.1, RestorationFilter::None);
            for unit in units.iter().filter(|unit| usize::from(unit.plane) == index) {
                filters.fill((unit.row.into(), unit.column.into()), (1, 1), unit.filter);
            }
            let unit_log2 = header.restoration.unit_log2[index];
            restoration::filter(plane, &edges, &filters, unit_log2, y, colour.bit_depth, threads);
        }
    }
}

fn round_up(size: u32, shift: u32) -> usize {
    ((size + (1 << shift >> 1)) >> shift) as usize
}
