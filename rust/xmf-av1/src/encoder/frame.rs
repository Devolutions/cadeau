//! What the frames of a recording and single pictures have in common.

use super::analysis::Analysis;
use super::coding::{Results, TileMemory, WrittenTile};
use super::memory::{reserve, resize, OutOfMemory};
use super::rate::Residuals;
use super::tile::{encode_tile, FrameInput};
use crate::block::FrameInfo;
use crate::entropy::Cdfs;
use crate::filter::filter_frame;
use crate::recon::ReferenceList;
use crate::tables::quantizer::ac_step;
use crate::threads::run_jobs;

/// How many times to cut a frame in two, for the threads. `changes` is the number of squares of 8x8 to code.
pub fn tile_cuts(threads: usize, changes: usize) -> u32 {
    /// Frames with less changes are fast enough with one thread.
    const MIN_CHANGES: usize = 2000;
    /// The lowest levels do not allow more tiles.
    const MAX_CUTS: u32 = 3;

    if threads == 1 || changes < MIN_CHANGES {
        return 0;
    }
    // The tiles do not need the same time, so there are more of them than threads.
    (threads.ilog2() + 1).min(MAX_CUTS)
}

/// Strength of the loop filter: the errors at the edges of the blocks are larger with a larger quantizer.
pub fn filter_level(quantizer: u8, analysis: &Analysis, residuals: &Residuals) -> u8 {
    // Not worth the time for a few squares. And what moves is already filtered.
    let min = analysis.copied_count().max(analysis.square_count() / 64);
    if residuals.count() < min as f32 {
        return 0;
    }
    let step = u32::from(ac_step(quantizer.into(), 8));
    (3 + step / 32).min(63) as u8
}

/// Codes the tiles of a frame. `memory` has the memory of those of the last frame.
pub fn encode_tiles(
    frame: &FrameInfo<'_>,
    references: &ReferenceList<'_, u8>,
    input: &FrameInput<'_>,
    cdfs: &Cdfs,
    threads: usize,
    memory: &mut Vec<TileMemory>,
) -> Result<Vec<WrittenTile>, OutOfMemory> {
    let tiles = &frame.header.tiles;
    let areas = tiles.row_starts.windows(2).flat_map(|rows| {
        let columns = tiles.column_starts.windows(2);
        columns.map(|columns| (rows[0]..rows[1], columns[0]..columns[1]))
    });
    let count = tiles.count().max(memory.len());
    reserve(memory, count)?;
    memory.resize_with(count, Default::default);
    let mut jobs = Vec::new();
    reserve(&mut jobs, tiles.count())?;
    jobs.extend(areas.zip(memory));
    let written = run_jobs(threads, jobs, |(area, memory)| {
        encode_tile(frame, references, area, input, cdfs.clone(), std::mem::take(memory))
    })?;
    let mut tiles = Vec::new();
    reserve(&mut tiles, written.len())?;
    for tile in written {
        tiles.push(tile?);
    }
    Ok(tiles)
}

/// Makes the picture of the decoder from the tiles.
pub fn finish_picture(
    frame: &FrameInfo<'_>,
    tiles: &mut [WrittenTile],
    results: &mut Results,
    threads: usize,
) -> Result<(), OutOfMemory> {
    join_tiles(frame, tiles, results)?;
    filter_frame(frame, &mut results.planes, &results.grids, &[], threads)
}

/// Puts the tiles together.
fn join_tiles(frame: &FrameInfo<'_>, tiles: &mut [WrittenTile], results: &mut Results) -> Result<(), OutOfMemory> {
    if let [tile] = tiles {
        std::mem::swap(&mut tile.memory.results, results);
        return Ok(());
    }
    let plane_count = frame.sequence.colour.plane_count();
    for (index, plane) in results.planes.iter_mut().enumerate().take(plane_count) {
        let shift = usize::from(index > 0);
        let size = ((frame.columns * 4) >> shift, (frame.rows * 4) >> shift);
        plane.resize(size, size)?;
    }
    results.grids.reset(frame, frame.rows, frame.columns)?;
    let columns = frame.columns / 2;
    results.qualities.clear();
    resize(&mut results.qualities, columns * frame.rows / 2, 0)?;
    for tile in tiles {
        let (row, column) = tile.origin;
        let part = &tile.memory.results;
        for (index, plane) in results.planes.iter_mut().enumerate().take(plane_count) {
            let shift = usize::from(index > 0);
            plane.paste((row * 4) >> shift, (column * 4) >> shift, &part.planes[index]);
        }
        results.grids.paste((row, column), &part.grids);
        let lines = results.qualities.chunks_exact_mut(columns).skip(row / 2);
        for (line, values) in lines.zip(part.qualities.chunks_exact(tile.columns / 2)) {
            line[column / 2..][..values.len()].copy_from_slice(values);
        }
    }
    Ok(())
}
