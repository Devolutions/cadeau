//! What happens to a frame once its tiles are decoded: assembly of the tile columns and loop filter.
//!
//! The specification filters superblock by superblock in raster order (8.8.1). Superblock (r, c)
//! changes samples of (r, c - 1) (the vertical edges on its left) and of (r - 1, c) (the
//! horizontal edges on its top reach 7 rows up), and the last superblock before it to change the
//! bottom rows of (r - 1, c) is (r - 1, c + 1). So row r may filter superblock c once row r - 1
//! has filtered superblock c + 1: rows run as a wavefront, each two superblocks behind the row
//! above, with the specification's result. Every row filters its own band: before superblock
//! c it copies the bottom rows of band r - 1 in that superblock column (shared by row r - 1 once
//! final for it) into its scratch rows, and once done it writes them back into band r - 1, which
//! is then final.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;

use super::frame::{band_heights, lock, Band, FrameInfo, Geometry, MiGrid, Pools, BAND_PAD};
use super::loopfilter::{filter_superblock, LfFrame, PlaneView};
use super::sample::Sample;
use super::tile::Strip;
use crate::error::Result;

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

/// Loop filters whole planes in place.
pub fn filter_whole<S: Sample>(planes: &mut Band<S>, geo: &Geometry, mi: &MiGrid, lf: &LfFrame) {
    let [y, u, v] = planes;
    let view = |data, p: usize| PlaneView {
        data,
        stride: geo.strides[p],
        oy: 0,
    };
    let mut views = [view(y, 0), view(u, 1), view(v, 2)];
    for row in (0..lf.mi_rows).step_by(8) {
        for col in (0..lf.mi_cols).step_by(8) {
            filter_superblock(&mut views, mi, lf, row, col);
        }
    }
}

/// Builds the bands of a frame from its tile columns, and loop filters them if `lf` is given.
pub fn build_bands<S: Sample>(
    info: &FrameInfo,
    geo: &Geometry,
    strips: &[Strip<S>],
    mi: &MiGrid,
    lf: Option<&LfFrame>,
    pools: &Pools,
    threads: usize,
) -> Result<Vec<Band<S>>> {
    let sb_rows = geo.heights[0] / 64;
    let sb_cols = geo.strides[0] / 64;
    let band_h = band_heights(info);
    let rows = (0..sb_rows)
        .map(|_| {
            let take = |height: usize, p: usize| S::pool(pools).take(height * geo.strides[p], S::default());
            Ok(Row {
                done: Mutex::new(0),
                progress: Condvar::new(),
                bottom: Mutex::new(match lf {
                    Some(_) => [take(BAND_PAD, 0)?, take(BAND_PAD, 1)?, take(BAND_PAD, 2)?],
                    None => Band::default(),
                }),
                band: Mutex::new([
                    take(band_h[0] + BAND_PAD, 0)?,
                    take(band_h[1] + BAND_PAD, 1)?,
                    take(band_h[2] + BAND_PAD, 2)?,
                ]),
            })
        })
        .collect::<Result<Vec<Row<S>>>>()?;
    let wave = Wave {
        geo,
        band_h,
        strips,
        mi,
        lf,
        sb_cols,
        rows,
        next: AtomicUsize::new(0),
        failed: AtomicBool::new(false),
    };
    // Rows that can be filtered at the same time.
    let parallel_rows = match lf {
        Some(_) => sb_rows.min(sb_cols.div_ceil(2)),
        None => sb_rows,
    };
    run_on_threads(threads.min(parallel_rows), &|| wave.work());

    let bands = wave.rows.into_iter().map(|row| {
        for plane in row.bottom.into_inner().unwrap_or_else(PoisonError::into_inner) {
            S::pool(pools).put(plane);
        }
        row.band.into_inner().unwrap_or_else(PoisonError::into_inner)
    });
    Ok(bands.collect())
}

/// One superblock row of the wavefront.
struct Row<S> {
    /// Superblocks filtered.
    done: Mutex<usize>,
    /// Signaled when `done` changes.
    progress: Condvar,
    /// The bottom `BAND_PAD` rows of the band of each plane, shared superblock column by column
    /// once final for this row, for the row below.
    bottom: Mutex<Band<S>>,
    /// Locked by the thread that filters the row, then by the one that filters the row below, to write its scratch
    /// rows back.
    band: Mutex<Band<S>>,
}

impl<S> Row<S> {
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
    band_h: [usize; 3],
    strips: &'a [Strip<S>],
    mi: &'a MiGrid,
    lf: Option<&'a LfFrame>,
    sb_cols: usize,
    rows: Vec<Row<S>>,
    /// The next row to take.
    next: AtomicUsize,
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
    /// Take rows and filter them until none is left. A row is only taken by a running thread, so
    /// a row waiting for the one above always waits for a thread that is making progress.
    fn work(&self) {
        let _guard = PanicGuard(self);
        loop {
            let r = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(row) = self.rows.get(r) else { return };
            let mut band = lock(&row.band);
            self.build_band(r, &mut band);
            if let Some(lf) = self.lf {
                if !self.filter_row(r, &mut band, lf) {
                    return;
                }
                drop(band);
                row.set_done(self.sb_cols);
            }
        }
    }

    /// Copies row `r` from the tile columns.
    fn build_band(&self, r: usize, band: &mut Band<S>) {
        for (p, dst) in band.iter_mut().enumerate() {
            let (stride, bh) = (self.geo.strides[p], self.band_h[p]);
            for strip in self.strips {
                let w = strip.strides[p];
                let x0 = strip.x_off[p];
                let src = strip.planes[p][r * bh * w..].chunks_exact(w);
                let dst = dst[BAND_PAD * stride..].chunks_exact_mut(stride);
                for (d, s) in dst.zip(src) {
                    d[x0..x0 + w].copy_from_slice(s);
                }
            }
        }
    }

    /// Filters row `r`. Returns false if another thread panicked.
    fn filter_row(&self, r: usize, band: &mut Band<S>, lf: &LfFrame) -> bool {
        let sb_cols = self.sb_cols;
        let above = r.checked_sub(1).map(|above| &self.rows[above]);
        for c in 0..sb_cols {
            if let Some(above) = above {
                // Superblock c + 1 of the row above is filtered: the bottom rows of its column c
                // are final for that row and go into our scratch rows.
                if !above.wait((c + 2).min(sb_cols), &self.failed) {
                    return false;
                }
                let bottom = lock(&above.bottom);
                for p in 0..3 {
                    self.copy_column(p, c, &bottom[p], &mut band[p]);
                }
            }
            let [y, u, v] = &mut *band;
            let mut views = [
                self.band_view(y, 0, r),
                self.band_view(u, 1, r),
                self.band_view(v, 2, r),
            ];
            filter_superblock(&mut views, self.mi, lf, r * 8, c * 8);
            // Superblock c filtered the left edge of column c, so column c - 1 is final here.
            if c > 0 {
                self.share_bottom(r, band, c - 1);
            }
            if c + 1 < sb_cols {
                self.rows[r].set_done(c + 1);
            }
        }
        self.share_bottom(r, band, sb_cols - 1);
        if let Some(above) = above {
            // The scratch rows now hold the final bottom rows of the band above.
            let mut above = lock(&above.band);
            for p in 0..3 {
                let n = BAND_PAD * self.geo.strides[p];
                let end = above[p].len();
                above[p][end - n..].copy_from_slice(&band[p][..n]);
            }
        }
        true
    }

    /// Share the bottom rows of superblock column `c` of row `r`'s band (final for this row).
    fn share_bottom(&self, r: usize, band: &Band<S>, c: usize) {
        let mut bottom = lock(&self.rows[r].bottom);
        for p in 0..3 {
            let src = &band[p][self.band_h[p] * self.geo.strides[p]..];
            self.copy_column(p, c, src, &mut bottom[p]);
        }
    }

    /// Copy the first `BAND_PAD` rows of superblock column `c` of plane `p`.
    fn copy_column(&self, p: usize, c: usize, src: &[S], dst: &mut [S]) {
        let stride = self.geo.strides[p];
        let width = stride / self.sb_cols;
        let columns = c * width..(c + 1) * width;
        for (d, s) in dst
            .chunks_exact_mut(stride)
            .zip(src.chunks_exact(stride))
            .take(BAND_PAD)
        {
            d[columns.clone()].copy_from_slice(&s[columns.clone()]);
        }
    }

    /// The loop filter's view of band `r` of plane `p`: the band's rows plus (below row 0) the
    /// scratch rows holding the bottom of band r - 1.
    fn band_view<'a>(&self, data: &'a mut [S], p: usize, r: usize) -> PlaneView<'a, S> {
        let stride = self.geo.strides[p];
        let (data, oy) = if r == 0 {
            (&mut data[BAND_PAD * stride..], 0)
        } else {
            (data, r * self.band_h[p] - BAND_PAD)
        };
        PlaneView { data, stride, oy }
    }
}

/// Mode info and segment ids of the whole frame from the tile column strips (whose mode info
/// buffers go back to the pool).
pub fn assemble_mi<S>(strips: &mut [Strip<S>], rows: usize, cols: usize, pools: &Pools) -> Result<(MiGrid, Vec<u8>)> {
    if let [strip] = strips {
        let mi = core::mem::take(&mut strip.mi);
        let seg_ids = core::mem::take(&mut strip.seg_ids);
        return Ok((MiGrid { cols, mi }, seg_ids));
    }
    let mut mi = pools.mi.take(rows * cols, Default::default())?;
    let mut seg_ids = vec![0; rows * cols];
    for strip in strips {
        let columns = strip.mi_col_start..strip.mi_col_end;
        for (d, s) in mi.chunks_exact_mut(cols).zip(strip.mi.chunks_exact(columns.len())) {
            d[columns.clone()].copy_from_slice(s);
        }
        for (d, s) in seg_ids
            .chunks_exact_mut(cols)
            .zip(strip.seg_ids.chunks_exact(columns.len()))
        {
            d[columns.clone()].copy_from_slice(s);
        }
        pools.mi.put(core::mem::take(&mut strip.mi));
    }
    Ok((MiGrid { cols, mi }, seg_ids))
}

/// Gives the buffers of the strips back to the pools.
pub fn recycle_strips<S: Sample>(strips: Vec<Strip<S>>, pools: &Pools) {
    for strip in strips {
        for plane in strip.planes {
            S::pool(pools).put(plane);
        }
        pools.mi.put(strip.mi);
    }
}
