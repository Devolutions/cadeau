//! Decoded frame storage and the per-8x8 mode info grid.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::sample::Sample;
use super::tables::{INTRA_FRAME, NONE};
use crate::error::{DecodeError, Result};

/// A motion vector in 1/8 sample units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mv {
    pub row: i16,
    pub col: i16,
}

impl Mv {
    pub const ZERO: Mv = Mv { row: 0, col: 0 };
    pub fn new(row: i32, col: i32) -> Mv {
        Mv {
            row: row as i16,
            col: col as i16,
        }
    }

    /// Whether a stream can contain this vector (`is_mv_valid` of libvpx). The limits are not symmetric.
    pub fn is_valid(self) -> bool {
        let is_valid = |component| component > -(1 << 14) && component < (1 << 14) - 1;
        is_valid(self.row) && is_valid(self.col)
    }
}

/// Mode info of one 8x8 block (the arrays of 6.4.4: Skips, TxSizes, MiSizes, YModes, SubModes,
/// RefFrames, InterpFilters, Mvs / SubMvs).
#[derive(Clone, Copy, Debug)]
pub struct MiInfo {
    pub sb_size: u8,
    pub skip: bool,
    pub tx_size: u8,
    pub y_mode: u8,
    pub sub_modes: [u8; 4],
    pub seg_id: u8,
    pub ref_frame: [i8; 2],
    pub interp_filter: u8,
    /// SubMvs[refList][b]; Mvs[refList] is `mv[refList][3]`.
    pub mv: [[Mv; 4]; 2],
}

impl Default for MiInfo {
    fn default() -> Self {
        MiInfo {
            sb_size: 0,
            skip: false,
            tx_size: 0,
            y_mode: 0,
            sub_modes: [0; 4],
            seg_id: 0,
            ref_frame: [INTRA_FRAME, NONE],
            interp_filter: 0,
            mv: [[Mv::ZERO; 4]; 2],
        }
    }
}

/// Mode info of a whole frame (MiRows x MiCols).
#[derive(Debug, Default)]
pub struct MiGrid {
    pub cols: usize,
    pub mi: Vec<MiInfo>,
}

impl MiGrid {
    #[inline]
    pub fn at(&self, r: usize, c: usize) -> &MiInfo {
        &self.mi[r * self.cols + c]
    }
}

/// Scratch rows above the samples of every band: the loop filter of superblock row r reads 8
/// and modifies up to 7 rows of row r - 1 (the 16-wide filter of the horizontal edges on top of
/// row r), so those rows are copied there while row r is filtered (see `post`).
pub const BAND_PAD: usize = 8;

/// Consecutive rows of a frame, per plane.
pub type Band<S> = [Vec<S>; 3];

/// Frame metadata from the frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    pub width: u32,
    pub height: u32,
    pub ss_x: bool,
    pub ss_y: bool,
    pub bit_depth: u8,
    pub color_space: u8,
    pub color_range: bool,
    pub render_width: u32,
    pub render_height: u32,
}

/// Sizes of the planes of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Allocated plane widths (whole superblocks) = row strides.
    pub strides: [usize; 3],
    /// Allocated plane heights (whole superblocks).
    pub heights: [usize; 3],
    /// Visible (cropped) plane sizes.
    pub vis: [(usize, usize); 3],
}

impl Geometry {
    pub fn new(info: &FrameInfo) -> Self {
        let (width, height) = (info.width as usize, info.height as usize);
        let (aw, ah) = (width.div_ceil(64) * 64, height.div_ceil(64) * 64);
        let (sx, sy) = (info.ss_x as usize, info.ss_y as usize);
        let chroma = ((width + sx) >> sx, (height + sy) >> sy);
        Self {
            strides: [aw, aw >> sx, aw >> sx],
            heights: [ah, ah >> sy, ah >> sy],
            vis: [(width, height), chroma, chroma],
        }
    }
}

/// A decoded frame, also used as reference.
pub struct Frame {
    pub info: FrameInfo,
    pub samples: Samples,
    pools: Arc<Pools>,
}

/// The planes of a frame.
pub enum Samples {
    /// 8 bits per sample.
    Bytes(Planes<u8>),
    /// 10 or 12 bits per sample.
    Words(Planes<u16>),
}

/// The samples of a frame.
///
/// They are either in a single band (`pad` = 0), or in one band per superblock row, each with `pad` scratch rows on top of
/// its own rows. The second form is what the parallel loop filter produces.
pub struct Planes<S> {
    pub strides: [usize; 3],
    /// Visible (cropped) plane sizes.
    pub vis: [(usize, usize); 3],
    /// Rows per band of each plane, without the scratch rows.
    band_h: [usize; 3],
    pad: usize,
    bands: Vec<Band<S>>,
}

impl Frame {
    pub fn new<S: Sample>(info: FrameInfo, planes: Planes<S>, pools: Arc<Pools>) -> Self {
        Self {
            info,
            samples: S::wrap(planes),
            pools,
        }
    }
}

impl<S: Sample> Planes<S> {
    /// Planes in a single band.
    pub fn whole(geo: &Geometry, band: Band<S>) -> Self {
        Self {
            strides: geo.strides,
            vis: geo.vis,
            band_h: geo.heights,
            pad: 0,
            bands: vec![band],
        }
    }

    /// Planes in one band per superblock row, with [`BAND_PAD`] scratch rows each.
    pub fn banded(info: &FrameInfo, geo: &Geometry, bands: Vec<Band<S>>) -> Self {
        Self {
            strides: geo.strides,
            vis: geo.vis,
            band_h: band_heights(info),
            pad: BAND_PAD,
            bands,
        }
    }

    /// Row `y` of plane `p` (all `strides[p]` samples).
    #[inline]
    pub fn row(&self, p: usize, y: usize) -> &[S] {
        let bh = self.band_h[p];
        let s = self.strides[p];
        let o = (y % bh + self.pad) * s;
        &self.bands[y / bh][p][o..o + s]
    }

    /// Rows `y0..y1` of plane `p` as one slice with stride `strides[p]` when they lie in one band:
    /// (band samples, offset of row y0).
    #[inline]
    pub fn span(&self, p: usize, y0: usize, y1: usize) -> Option<(&[S], usize)> {
        let bh = self.band_h[p];
        let r = y0 / bh;
        if (y1 - 1) / bh != r {
            return None;
        }
        Some((&self.bands[r][p], (y0 % bh + self.pad) * self.strides[p]))
    }

    /// The visible rows of plane `p` as one slice with stride `strides[p]`, if they are in a single band.
    pub fn whole_plane(&self, p: usize) -> Option<&[S]> {
        let rows = self.vis[p].1;
        let (samples, start) = self.span(p, 0, rows)?;
        samples.get(start..start + rows * self.strides[p])
    }

    fn recycle(&mut self, pools: &Pools) {
        for plane in self.bands.drain(..).flatten() {
            S::pool(pools).put(plane);
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        match &mut self.samples {
            Samples::Bytes(planes) => planes.recycle(&self.pools),
            Samples::Words(planes) => planes.recycle(&self.pools),
        }
    }
}

/// Rows of a superblock row in each plane.
pub fn band_heights(info: &FrameInfo) -> [usize; 3] {
    let chroma = 64 >> info.ss_y as usize;
    [64, chroma, chroma]
}

/// Recycled buffers (strip / frame planes, mode info), so that steady-state decoding does not
/// allocate (and page-fault) megabytes per frame.
pub struct Pool<T> {
    /// `None` once closed.
    bufs: Mutex<Option<Vec<Vec<T>>>>,
}

/// More than the buffers of a frame made of bands, so that the buffers of a frame are all reused.
const MAX_POOLED: usize = 1024;

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self {
            bufs: Mutex::new(Some(Vec::new())),
        }
    }
}

impl<T: Clone> Pool<T> {
    /// A buffer of `len` elements with unspecified contents: those of a recycled buffer, else `fill`.
    pub fn take(&self, len: usize, fill: T) -> Result<Vec<T>> {
        let found = {
            let mut bufs = lock(&self.bufs);
            bufs.as_mut().and_then(|bufs| {
                let i = bufs.iter().rposition(|v| v.len() == len)?;
                Some(bufs.swap_remove(i))
            })
        };
        if let Some(v) = found {
            return Ok(v);
        }
        let mut v = Vec::new();
        v.try_reserve_exact(len).map_err(|_| DecodeError::OutOfMemory)?;
        v.resize(len, fill);
        Ok(v)
    }

    /// Keeps a buffer for later, or frees it if the pool is closed.
    pub fn put(&self, v: Vec<T>) {
        if v.is_empty() {
            return;
        }
        if let Some(bufs) = lock(&self.bufs).as_mut() {
            if bufs.len() < MAX_POOLED {
                bufs.push(v);
            }
        }
    }

    fn close(&self) {
        *lock(&self.bufs) = None;
    }

    /// Number of elements in the buffers of the pool.
    #[cfg(test)]
    pub fn pooled_len(&self) -> usize {
        lock(&self.bufs).iter().flatten().map(Vec::len).sum()
    }
}

/// The buffer pools of a decoder, for frames of one size and format.
#[derive(Default)]
pub struct Pools {
    pub bytes: Pool<u8>,
    pub words: Pool<u16>,
    pub mi: Pool<MiInfo>,
}

impl Pools {
    /// Frees the unused buffers, and from now on those of the frames that still use these pools, once dropped.
    pub fn close(&self) {
        self.bytes.close();
        self.words.close();
        self.mi.close();
    }
}

/// Locks a mutex whose data stays valid if another thread panics.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
