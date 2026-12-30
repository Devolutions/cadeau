//! Decoded frame storage and the per-8x8 mode info grid.

use std::fmt;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytemuck::allocation::try_zeroed_slice_box;
use bytemuck::Zeroable;

use super::sample::Sample;
use super::tables::{INTRA_FRAME, NONE};
use crate::error::{DecodeError, Result};

/// A motion vector in 1/8 sample units.
///
/// The two components are in one value. As two fields, they would often be written one after the other and then read
/// together, for which the processor has to wait until the writes are done.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Mv(u32);

impl Mv {
    pub const ZERO: Mv = Mv(0);

    /// The lowest 16 bits of each component.
    #[inline]
    pub fn new(row: i32, col: i32) -> Mv {
        Mv(row as u32 & 0xFFFF | (col as u32) << 16)
    }

    #[inline]
    pub fn row(self) -> i16 {
        self.0 as i16
    }

    #[inline]
    pub fn col(self) -> i16 {
        (self.0 >> 16) as i16
    }

    /// Rounds towards zero to 1/4 samples.
    #[inline]
    pub fn toward_zero(self) -> Mv {
        let round = |component: i16| i32::from(component - component % 2);
        Mv::new(round(self.row()), round(self.col()))
    }

    /// Whether a stream can contain this vector (`is_mv_valid` of libvpx). The limits are not symmetric.
    pub fn is_valid(self) -> bool {
        let is_valid = |component| component > -(1 << 14) && component < (1 << 14) - 1;
        is_valid(self.row()) && is_valid(self.col())
    }
}

impl fmt::Debug for Mv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Mv({}, {})", self.row(), self.col())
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

/// Mode info of the blocks in some columns of a frame, by MI.
///
/// There is only one for each block, because large blocks have many positions.
#[derive(Debug, Default)]
pub struct MiGrid {
    pub cols: usize,
    /// For each position, which block is there. The positions that are not decoded have the first block.
    positions: Vec<u32>,
    /// The first one does not belong to the frame.
    blocks: Vec<MiInfo>,
}

impl MiGrid {
    pub fn new(rows: usize, cols: usize, pools: &Pools) -> Result<Self> {
        let mut positions = pools.positions.take(rows * cols)?;
        positions.fill(0);
        let mut blocks = pools.blocks.take_any();
        blocks.clear();
        blocks.push(MiInfo::default());
        Ok(MiGrid {
            cols,
            positions,
            blocks,
        })
    }

    #[inline]
    pub fn at(&self, r: usize, c: usize) -> &MiInfo {
        &self.blocks[self.positions[r * self.cols + c] as usize]
    }

    /// Adds a block at these rows and columns.
    #[inline]
    pub fn add(&mut self, rows: Range<usize>, cols: Range<usize>, info: MiInfo) -> Result<()> {
        if self.blocks.len() == self.blocks.capacity() {
            let more = self.blocks.len();
            self.blocks.try_reserve(more).map_err(|_| DecodeError::OutOfMemory)?;
        }
        let block = self.blocks.len() as u32;
        self.blocks.push(info);
        for r in rows {
            let row = &mut self.positions[r * self.cols..][cols.clone()];
            // With these lengths, that all the blocks inside the frame have, the compiler needs no loop.
            match row.len() {
                1 => row[..1].fill(block),
                2 => row[..2].fill(block),
                4 => row[..4].fill(block),
                8 => row[..8].fill(block),
                _ => row.fill(block),
            }
        }
        Ok(())
    }

    /// Adds all the blocks of a grid with the same rows, from the column `first`.
    pub fn append(&mut self, other: &Self, first: usize) -> Result<()> {
        let base = self.blocks.len() as u32;
        self.blocks
            .try_reserve(other.blocks.len())
            .map_err(|_| DecodeError::OutOfMemory)?;
        self.blocks.extend_from_slice(&other.blocks);
        let rows = self.positions.chunks_exact_mut(self.cols);
        for (row, others) in rows.zip(other.positions.chunks_exact(other.cols)) {
            for (position, other) in row[first..].iter_mut().zip(others) {
                *position = base + other;
            }
        }
        Ok(())
    }

    /// Gives the buffers back.
    pub fn recycle(self, pools: &Pools) {
        pools.positions.put(self.positions);
        pools.blocks.put(self.blocks);
    }
}

/// A buffer for each plane.
pub type Buffers<S> = [Vec<S>; 3];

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

/// Sizes of the planes of a frame, and of their samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Allocated plane widths (whole superblocks) = row strides.
    pub strides: [usize; 3],
    /// Allocated plane heights (whole superblocks).
    pub heights: [usize; 3],
    /// Visible (cropped) plane sizes.
    pub vis: [(usize, usize); 3],
    /// Whether the samples have more than 8 bits. They are then in other buffers.
    pub has_words: bool,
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
            has_words: info.bit_depth > 8,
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
pub struct Planes<S> {
    pub strides: [usize; 3],
    /// Visible (cropped) plane sizes.
    pub vis: [(usize, usize); 3],
    samples: Buffers<S>,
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
    /// `samples` has the sizes of `geo`.
    pub fn new(geo: &Geometry, samples: Buffers<S>) -> Self {
        Self {
            strides: geo.strides,
            vis: geo.vis,
            samples,
        }
    }

    /// The rows of plane `p` from the row `y`, `strides[p]` samples each.
    #[inline]
    pub fn rows_from(&self, p: usize, y: usize) -> &[S] {
        &self.samples[p][y * self.strides[p]..]
    }

    /// The visible rows of plane `p`, `strides[p]` samples each.
    pub fn visible_rows(&self, p: usize) -> &[S] {
        &self.samples[p][..self.vis[p].1 * self.strides[p]]
    }

    fn recycle(&mut self, pools: &Pools) {
        S::pool(pools).put_frame(core::mem::take(&mut self.samples));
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

/// Recycled buffers (strip / frame planes, mode info), so that steady-state decoding does not
/// allocate (and page-fault) megabytes per frame.
pub struct Pool<T> {
    /// `None` once closed.
    bufs: Mutex<Option<Vec<Vec<T>>>>,
}

/// Number of unused frames worth keeping: a frame can replace the 8 references, and the last two shown.
///
/// The caller can release any number of frames. The other buffers never leave the decoder, so it cannot have more of them
/// than it needs.
const MAX_UNUSED_FRAMES: usize = 10;

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self {
            bufs: Mutex::new(Some(Vec::new())),
        }
    }
}

impl<T: Zeroable> Pool<T> {
    /// A buffer of `len` elements with unspecified contents: those of a recycled buffer, else zeros.
    pub fn take(&self, len: usize) -> Result<Vec<T>> {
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
        // The system has cleared most of this memory already. To fill it again would double the time of the first frames.
        let buffer = try_zeroed_slice_box(len).map_err(|()| DecodeError::OutOfMemory)?;
        Ok(buffer.into_vec())
    }
}

impl<T> Pool<T> {
    /// A buffer of any length with unspecified contents.
    pub fn take_any(&self) -> Vec<T> {
        lock(&self.bufs).as_mut().and_then(Vec::pop).unwrap_or_default()
    }

    /// Keeps a buffer for later, or frees it if the pool is closed.
    pub fn put(&self, v: Vec<T>) {
        if v.is_empty() {
            return;
        }
        if let Some(bufs) = lock(&self.bufs).as_mut() {
            bufs.push(v);
        }
    }

    /// Keeps the planes of a frame for later, or frees them if the pool is closed or has enough of them.
    fn put_frame(&self, planes: [Vec<T>; 3]) {
        // Planes with the same length, like those of the chroma, replace each other.
        let lens = [planes[0].len(), planes[1].len(), planes[2].len()];
        let planes_per_frame = lens.map(|len| lens.iter().filter(|&&other| other == len).count());
        if let Some(bufs) = lock(&self.bufs).as_mut() {
            for (plane, per_frame) in planes.into_iter().zip(planes_per_frame) {
                let unused = bufs.iter().filter(|buf| buf.len() == plane.len()).count();
                if !plane.is_empty() && unused < MAX_UNUSED_FRAMES * per_frame {
                    bufs.push(plane);
                }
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
    /// See [`MiGrid`].
    pub positions: Pool<u32>,
    pub blocks: Pool<MiInfo>,
}

impl Pools {
    /// Frees the unused buffers, and from now on those of the frames that still use these pools, once dropped.
    pub fn close(&self) {
        self.bytes.close();
        self.words.close();
        self.positions.close();
        self.blocks.close();
    }
}

/// Locks a mutex whose data stays valid if another thread panics.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
