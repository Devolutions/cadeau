//! What happens to a frame once its tiles are decoded: assembly of the tile columns and loop filter.
//!
//! The specification filters superblock by superblock in raster order (8.8.1). Superblock (r, c) changes samples of
//! (r, c - 1) (the vertical edges on its left) and of (r - 1, c) (the horizontal edges on its top reach 7 rows up), and the
//! last superblock before it to change the bottom rows of (r - 1, c) is (r - 1, c + 1). So row r may filter superblock c
//! once row r - 1 has filtered superblock c + 1: rows run as a wavefront, each two superblocks behind the row above, with
//! the specification's result.
//!
//! A thread copies the superblocks of its row from the tile columns to a buffer, filters them there, and copies them to the
//! planes of the frame. This buffer also has the bottom rows of the row above, which that row shares once it does not
//! change them anymore. Each row writes them for the row above, so that all the rows have their own part of the planes.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;

use super::frame::{lock, Buffers, Geometry, MiGrid, Pools};
use super::loopfilter::{filter_superblock, Decoded, LfFrame, PlaneView};
use super::sample::Sample;
use super::tile::Strip;
use crate::error::Result;

/// Rows of the superblocks above that the loop filter of a row of superblocks reads. It changes at most 7 of them.
const ROWS_ABOVE: usize = 8;

/// Runs `work` on the calling thread and on up to `threads - 1` other threads.
///
/// `work` must split the work between its calls. It must not rely on the number of calls, since a thread may fail to
/// start.
pub fn run_on_threads(threads: usize, work: &(dyn Fn() + Sync)) {
    thread::scope(|scope| {
        for _ in 1..threads {
            if thread::Builder::new().spawn_scoped(scope, work).is_err() {
                break;
            }
        }
        work();
    });
}

/// Loop filters a row of superblocks of whole planes in place. The rows above must be filtered.
pub fn filter_row<S: Sample>(planes: &mut Buffers<S>, strides: [usize; 3], mi: &MiGrid, lf: &LfFrame, row: usize) {
    let [y, u, v] = planes;
    let view = |data, p: usize| PlaneView {
        data,
        stride: strides[p],
        oy: 0,
    };
    let mut views = [view(y, 0), view(u, 1), view(v, 2)];
    for col in (0..lf.mi_cols).step_by(8) {
        filter_superblock(&mut views, &Decoded(mi, lf), row, col);
    }
}

/// Builds the planes of a frame from its tile columns, and loop filters them if `lf` is given.
pub fn assemble_planes<S: Sample>(
    geo: &Geometry,
    strips: &[Strip<S>],
    mi: &MiGrid,
    lf: Option<&LfFrame>,
    pools: &Pools,
    threads: usize,
) -> Result<Buffers<S>> {
    let sb_rows = geo.heights[0] / 64;
    let sb_cols = geo.strides[0] / 64;
    let sb_heights = geo.heights.map(|height| height / sb_rows);
    // Buffers with some rows of each plane.
    let take = |rows: [usize; 3]| -> Result<Buffers<S>> {
        let take = |p: usize| S::pool(pools).take(rows[p] * geo.strides[p], S::default());
        Ok([take(0)?, take(1)?, take(2)?])
    };
    // Rows of superblocks that can be filtered at the same time.
    let parallel_rows = match lf {
        Some(_) => sb_rows.min(sb_cols.div_ceil(2)),
        None => sb_rows,
    };
    let threads = threads.min(parallel_rows);

    let mut planes = take(geo.heights)?;
    let [y, u, v] = &mut planes;
    let mut rests = [y, u, v].map(Vec::as_mut_slice);
    let mut rows = Vec::with_capacity(sb_rows);
    let mut buffers = Vec::with_capacity(threads);
    for r in 0..sb_rows {
        let mut parts = <[&mut [S]; 3]>::default();
        for (p, rest) in rests.iter_mut().enumerate() {
            let first = first_row(r, sb_heights[p]);
            let end = if r + 1 < sb_rows {
                first_row(r + 1, sb_heights[p])
            } else {
                geo.heights[p]
            };
            (parts[p], *rest) = core::mem::take(rest).split_at_mut((end - first) * geo.strides[p]);
        }
        rows.push(Row {
            done: Mutex::new(0),
            progress: Condvar::new(),
            bottom: Mutex::new(match lf {
                Some(_) => take([ROWS_ABOVE; 3])?,
                None => Buffers::default(),
            }),
            planes: Mutex::new(parts),
        });
    }
    if lf.is_some() {
        for _ in 0..threads {
            buffers.push(take(sb_heights.map(|height| ROWS_ABOVE + height))?);
        }
    }
    let wave = Wave {
        geo,
        sb_heights,
        strips,
        mi,
        lf,
        sb_cols,
        rows,
        next: AtomicUsize::new(0),
        buffers: Mutex::new(buffers),
        failed: AtomicBool::new(false),
    };
    run_on_threads(threads, &|| wave.work());

    let bottoms = wave.rows.into_iter().map(|row| row.bottom);
    let buffers = wave.buffers.into_inner().unwrap_or_else(PoisonError::into_inner);
    let bottoms = bottoms.map(|bottom| bottom.into_inner().unwrap_or_else(PoisonError::into_inner));
    for buffer in bottoms.chain(buffers).flatten() {
        S::pool(pools).put(buffer);
    }
    Ok(planes)
}

/// First row of a plane that the row of superblocks `r` writes. `height` is the height of a superblock.
fn first_row(r: usize, height: usize) -> usize {
    (r * height).saturating_sub(ROWS_ABOVE)
}

/// One superblock row of the wavefront.
struct Row<'a, S> {
    /// Superblocks filtered.
    done: Mutex<usize>,
    /// Signaled when `done` changes.
    progress: Condvar,
    /// The bottom rows of each plane, shared superblock by superblock once final for this row, for the row below.
    bottom: Mutex<Buffers<S>>,
    /// The part of each plane that this row writes, see [`first_row`].
    planes: Mutex<[&'a mut [S]; 3]>,
}

impl<S> Row<'_, S> {
    /// Waits until the row has filtered `need` superblocks. Returns false if `failed` is set.
    fn wait(&self, need: usize, failed: &AtomicBool) -> bool {
        let mut done = lock(&self.done);
        while *done < need {
            if failed.load(Ordering::SeqCst) {
                return false;
            }
            done = self.progress.wait(done).unwrap_or_else(PoisonError::into_inner);
        }
        true
    }

    fn set_done(&self, superblocks: usize) {
        *lock(&self.done) = superblocks;
        self.progress.notify_all();
    }
}

/// The shared state of a frame's loop filter wavefront.
struct Wave<'a, S> {
    geo: &'a Geometry,
    /// Height of a superblock in each plane.
    sb_heights: [usize; 3],
    strips: &'a [Strip<S>],
    mi: &'a MiGrid,
    lf: Option<&'a LfFrame>,
    sb_cols: usize,
    rows: Vec<Row<'a, S>>,
    /// The next row to take.
    next: AtomicUsize,
    /// One for each thread, for a row of superblocks and [`ROWS_ABOVE`].
    buffers: Mutex<Vec<Buffers<S>>>,
    /// Set when a thread panics, so that the others do not wait for its row forever.
    failed: AtomicBool,
}

/// Wakes the other threads if the current one panics.
struct PanicGuard<'a, 'b, S>(&'a Wave<'b, S>);

impl<S> Drop for PanicGuard<'_, '_, S> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.failed.store(true, Ordering::SeqCst);
            for row in &self.0.rows {
                let _done = lock(&row.done);
                row.progress.notify_all();
            }
        }
    }
}

impl<S: Sample> Wave<'_, S> {
    /// Takes rows and filters them until none is left. A row is only taken by a running thread, so a row waiting for the
    /// one above always waits for a thread that is making progress.
    fn work(&self) {
        let _guard = PanicGuard(self);
        let buffer = lock(&self.buffers).pop();
        let mut filter = self.lf.zip(buffer);
        loop {
            let r = self.next.fetch_add(1, Ordering::Relaxed);
            if r >= self.rows.len() {
                break;
            }
            match &mut filter {
                Some((lf, buffer)) => {
                    if !self.filter_row(r, buffer, lf) {
                        break;
                    }
                }
                None => self.copy_row(r),
            }
        }
        if let Some((_, buffer)) = filter {
            lock(&self.buffers).push(buffer);
        }
    }

    /// Copies the part of the planes of row `r` from the tile columns.
    fn copy_row(&self, r: usize) {
        let mut planes = lock(&self.rows[r].planes);
        for (p, plane) in planes.iter_mut().enumerate() {
            let first = first_row(r, self.sb_heights[p]);
            for strip in self.strips {
                let (width, x) = (strip.strides[p], strip.x_off[p]);
                let rows = strip.planes[p][first * width..].chunks_exact(width);
                for (to, from) in plane.chunks_exact_mut(self.geo.strides[p]).zip(rows) {
                    to[x..x + width].copy_from_slice(from);
                }
            }
        }
    }

    /// Filters row `r`. Returns false if another thread panicked.
    fn filter_row(&self, r: usize, buffer: &mut Buffers<S>, lf: &LfFrame) -> bool {
        let row = &self.rows[r];
        let mut planes = lock(&row.planes);
        let above = r.checked_sub(1).map(|above| &self.rows[above]);
        for strip in self.strips {
            for c in strip.mi_col_start / 8..strip.mi_col_end.div_ceil(8) {
                self.load(strip, r, c, buffer);
                if let Some(above) = above {
                    // Once the superblock c + 1 of the row above is filtered, that row does not change its bottom rows in
                    // the column c anymore.
                    if !above.wait((c + 2).min(self.sb_cols), &self.failed) {
                        return false;
                    }
                    let bottom = lock(&above.bottom);
                    for p in 0..3 {
                        self.copy_column(p, c, &bottom[p], &mut buffer[p]);
                    }
                }
                let [y, u, v] = &mut *buffer;
                let mut views = [self.view(y, 0, r), self.view(u, 1, r), self.view(v, 2, r)];
                filter_superblock(&mut views, &Decoded(self.mi, lf), r * 8, c * 8);
                // This also changed the end of the column c - 1, for the last time.
                if c > 0 {
                    self.store(r, c - 1, buffer, &mut planes);
                }
                if c + 1 < self.sb_cols {
                    row.set_done(c + 1);
                }
            }
        }
        self.store(r, self.sb_cols - 1, buffer, &mut planes);
        row.set_done(self.sb_cols);
        true
    }

    /// Copies the superblock `c` of row `r` from its tile column.
    fn load(&self, strip: &Strip<S>, r: usize, c: usize, buffer: &mut Buffers<S>) {
        for (p, buffer) in buffer.iter_mut().enumerate() {
            let (stride, height) = (self.geo.strides[p], self.sb_heights[p]);
            let width = stride / self.sb_cols;
            let x = c * width;
            let from = strip.planes[p][r * height * strip.strides[p]..].chunks_exact(strip.strides[p]);
            let to = buffer[ROWS_ABOVE * stride..].chunks_exact_mut(stride);
            for (to, from) in to.zip(from) {
                to[x..x + width].copy_from_slice(&from[x - strip.x_off[p]..][..width]);
            }
        }
    }

    /// Copies the superblock `c` of row `r` to the planes, and shares its bottom rows. Both are final for this row.
    fn store(&self, r: usize, c: usize, buffer: &Buffers<S>, planes: &mut [&mut [S]; 3]) {
        for (p, plane) in planes.iter_mut().enumerate() {
            let above = if r == 0 { ROWS_ABOVE * self.geo.strides[p] } else { 0 };
            self.copy_column(p, c, &buffer[p][above..], plane);
        }
        if r + 1 < self.rows.len() {
            let mut bottom = lock(&self.rows[r].bottom);
            for p in 0..3 {
                let from = &buffer[p][self.sb_heights[p] * self.geo.strides[p]..];
                self.copy_column(p, c, from, &mut bottom[p]);
            }
        }
    }

    /// Copies the rows of superblock `c` of plane `p` that both buffers have.
    fn copy_column(&self, p: usize, c: usize, from: &[S], to: &mut [S]) {
        let stride = self.geo.strides[p];
        let width = stride / self.sb_cols;
        let columns = c * width..(c + 1) * width;
        for (to, from) in to.chunks_exact_mut(stride).zip(from.chunks_exact(stride)) {
            to[columns.clone()].copy_from_slice(&from[columns.clone()]);
        }
    }

    /// The buffer of row `r` of plane `p`, as the loop filter sees it.
    fn view<'a>(&self, buffer: &'a mut [S], p: usize, r: usize) -> PlaneView<'a, S> {
        let stride = self.geo.strides[p];
        let (data, oy) = if r == 0 {
            (&mut buffer[ROWS_ABOVE * stride..], 0)
        } else {
            (buffer, r * self.sb_heights[p] - ROWS_ABOVE)
        };
        PlaneView { data, stride, oy }
    }
}

/// Mode info and segment ids of the whole frame from the tile column strips.
pub fn assemble_mi<S>(strips: &mut [Strip<S>], rows: usize, cols: usize, pools: &Pools) -> Result<(MiGrid, Vec<u8>)> {
    if let [strip] = strips {
        return Ok((core::mem::take(&mut strip.mi), core::mem::take(&mut strip.seg_ids)));
    }
    let mut mi = MiGrid::new(rows, cols, pools)?;
    let mut seg_ids = vec![0; rows * cols];
    for strip in strips {
        let columns = strip.mi_col_start..strip.mi_col_end;
        mi.append(&strip.mi, columns.start)?;
        for (d, s) in seg_ids
            .chunks_exact_mut(cols)
            .zip(strip.seg_ids.chunks_exact(columns.len()))
        {
            d[columns.clone()].copy_from_slice(s);
        }
    }
    Ok((mi, seg_ids))
}

/// Gives the buffers of the strips back to the pools.
pub fn recycle_strips<S: Sample>(strips: Vec<Strip<S>>, pools: &Pools) {
    for strip in strips {
        for plane in strip.planes {
            S::pool(pools).put(plane);
        }
        strip.mi.recycle(pools);
    }
}
