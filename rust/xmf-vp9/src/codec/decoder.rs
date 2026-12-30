//! Frame decoding: headers, tile scheduling (tile columns in parallel), probability adaptation and
//! reference frame management.

use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::boolcoder::BoolDecoder;
use super::first_n;
use super::frame::{lock, Frame, FrameInfo, Geometry, MiGrid, Planes, Pools};
use super::header::{
    is_valid_ref_size, parse_compressed, parse_uncompressed, FrameHeader, HeaderState, Segmentation, Slots, KEY_FRAME,
};
use super::loopfilter::LfFrame;
use super::post::{assemble_mi, assemble_planes, filter_row, recycle_strips};
use super::probs::{adapt_coef_probs, adapt_noncoef_probs, Counts, FrameContext};
use super::sample::Sample;
use super::tables::*;
use super::tile::{FrameShared, RefUse, Strip, TileDecoder};
use super::workers::Workers;
use crate::error::{corrupt, DecodeError, Result};

/// Frames narrower than this many superblocks are decoded on one thread.
const MIN_PARALLEL_SB_COLS: usize = 4;

/// Result of decoding one frame.
pub struct Decoded {
    /// Bytes of data that the frame uses. More frames may follow.
    pub consumed: usize,
    /// The frame to show, if any. It may be an older one.
    pub shown: Option<Arc<Frame>>,
}

/// Decodes frames one by one and keeps the state that persists between them.
pub struct FrameDecoder {
    st: HeaderState,
    slots: Slots,
    prev_mi: Option<MiGrid>,
    prev_seg_ids: Vec<u8>,
    last_size: Option<(u32, u32)>,
    last_show_frame: bool,
    /// Buffers for frames with the planes of `geometry`.
    pools: Arc<Pools>,
    geometry: Option<Geometry>,
    workers: Workers,
    max_pixels: u64,
}

impl Drop for FrameDecoder {
    /// Frames that outlive the decoder must not keep its unused buffers.
    fn drop(&mut self) {
        self.pools.close();
    }
}

/// A frame to decode, once its headers are read.
struct Job<'a> {
    h: &'a FrameHeader,
    fc: &'a FrameContext,
    tiles: &'a [&'a [u8]],
    info: FrameInfo,
    geo: Geometry,
    /// Mode info of the previous frame when UsePrevFrameMvs is 1.
    prev_mi: Option<&'a MiGrid>,
    counting: bool,
}

/// What the tiles of a frame give.
struct Reconstruction {
    frame: Frame,
    mi: MiGrid,
    seg_ids: Vec<u8>,
    counts: Box<Counts>,
    /// Bytes of tile data used.
    tiles_len: usize,
}

/// Mode info columns or rows of tile `i` (6.4.1).
fn tile_range(i: usize, mis: usize, log2: u32) -> core::ops::Range<usize> {
    let sbs = (mis + 7) >> 3;
    let offset = |i: usize| (((i * sbs) >> log2) << 3).min(mis);
    offset(i)..offset(i + 1)
}

impl FrameDecoder {
    /// A decoder that uses up to `threads` threads, for frames of up to `max_pixels` luma samples.
    pub fn new(threads: usize, max_pixels: u64) -> Self {
        Self {
            st: HeaderState::default(),
            slots: Slots::default(),
            prev_mi: None,
            prev_seg_ids: Vec::new(),
            last_size: None,
            last_show_frame: false,
            pools: Arc::default(),
            geometry: None,
            workers: Workers::new(threads),
            max_pixels,
        }
    }

    /// Decodes the frame at the start of `data`.
    ///
    /// After an error, only a key frame or an intra-only frame can be decoded.
    pub fn decode_frame(&mut self, data: &[u8]) -> Result<Decoded> {
        let result = self.try_decode_frame(data);
        if result.is_err() {
            self.st.need_resync = true;
        }
        result
    }

    fn try_decode_frame(&mut self, data: &[u8]) -> Result<Decoded> {
        let mut h = parse_uncompressed(data, &mut self.st, &mut self.slots, self.max_pixels)?;
        if h.show_existing_frame {
            let frame = &self.slots[h.frame_to_show_map_idx as usize];
            let frame = frame.as_ref().ok_or(DecodeError::KeyFrameRequired)?;
            return Ok(Decoded {
                consumed: h.uncompressed_size,
                // Like libvpx, do not show old frames after an error.
                shown: (!self.st.need_resync).then(|| Arc::clone(frame)),
            });
        }
        let (mi_rows, mi_cols) = (h.mi_rows as usize, h.mi_cols as usize);

        let compressed = data[h.uncompressed_size..].get(..h.header_size_in_bytes);
        let compressed = compressed.ok_or(corrupt("truncated compressed header"))?;
        let mut fc = self.st.contexts[h.frame_context_idx as usize]
            .clone()
            .ok_or(corrupt("uninitialized probabilities"))?;
        parse_compressed(compressed, &mut h, &mut fc)?;
        let tiles_start = h.uncompressed_size + h.header_size_in_bytes;
        let tiles = split_tiles(&h, &data[tiles_start..])?;

        // compute_image_size semantics (7.2.6).
        let size = (h.width, h.height);
        let size_changed = self.last_size != Some(size);
        let info = h.frame_info();
        let geo = Geometry::new(&info);
        if self.geometry.replace(geo) != Some(geo) {
            // The references may keep the old pools alive for long, so they must not collect buffers anymore.
            core::mem::take(&mut self.pools).close();
            // Only used by the next frame if it has the same size.
            self.prev_mi = None;
        }
        if self.st.reset_segment_map || size_changed {
            self.prev_seg_ids.clear();
            self.prev_seg_ids.resize(mi_rows * mi_cols, 0);
            self.st.reset_segment_map = false;
        }
        let use_prev_mvs = !size_changed && self.last_show_frame && !h.error_resilient_mode && !h.frame_is_intra;
        self.last_size = Some(size);
        self.last_show_frame = h.show_frame;

        // Backward adaptation needs the number of occurrences of each symbol.
        let counting = !h.error_resilient_mode && !h.frame_parallel_decoding_mode;
        let job = Job {
            h: &h,
            fc: &fc,
            tiles: &tiles,
            info,
            geo,
            prev_mi: self.prev_mi.as_ref().filter(|_| use_prev_mvs),
            counting,
        };
        let Reconstruction {
            frame,
            mi,
            seg_ids,
            counts,
            tiles_len,
        } = if info.bit_depth == 8 {
            self.reconstruct::<u8>(&job)?
        } else {
            self.reconstruct::<u16>(&job)?
        };
        let frame = Arc::new(frame);

        if h.refresh_frame_context {
            if counting {
                fc = self.adapted_probabilities(&h, &fc, &counts)?;
            }
            self.st.contexts[h.frame_context_idx as usize] = Some(fc);
        }
        if self.st.seg.enabled && self.st.seg.update_map {
            self.prev_seg_ids = seg_ids;
        }
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if (h.refresh_frame_flags >> i) & 1 == 1 {
                *slot = Some(Arc::clone(&frame));
            }
        }
        if let Some(old) = self.prev_mi.replace(mi) {
            old.recycle(&self.pools);
        }
        Ok(Decoded {
            consumed: tiles_start + tiles_len,
            shown: h.show_frame.then_some(frame),
        })
    }

    /// Decodes the tiles of a frame, and applies the loop filter.
    fn reconstruct<S: Sample>(&self, job: &Job<'_>) -> Result<Reconstruction> {
        let Job { h, info, geo, .. } = job;
        let (mi_rows, mi_cols) = (h.mi_rows as usize, h.mi_cols as usize);
        let shared = FrameShared::<S> {
            h,
            fc: job.fc,
            seg: &self.st.seg,
            prev_seg_ids: &self.prev_seg_ids,
            prev_mi: job.prev_mi,
            refs: scaled_references(h, &self.slots),
            seg_q: segment_quantizers(h, &self.st.seg),
            counting: job.counting,
            pools: &self.pools,
        };
        let threads = if h.sb64_cols as usize > MIN_PARALLEL_SB_COLS {
            self.workers.threads()
        } else {
            1
        };
        let lf = (self.st.lf.level > 0).then(|| {
            LfFrame::new(
                &self.st.lf,
                &self.st.seg,
                mi_rows,
                mi_cols,
                info.ss_x,
                info.ss_y,
                info.bit_depth,
            )
        });
        let (mut strips, tiles_len) = if threads == 1 {
            decode_and_filter(&shared, job.tiles, lf.as_ref())?
        } else {
            decode_tiles(&shared, job.tiles, &self.workers)?
        };
        let mut counts = Box::<Counts>::default();
        if job.counting {
            for strip in &strips {
                counts.add(&strip.counts);
            }
        }

        let (mi, seg_ids) = assemble_mi(&mut strips, mi_rows, mi_cols, &self.pools)?;
        let samples = match strips.as_mut_slice() {
            [strip] if threads == 1 => core::mem::take(&mut strip.planes),
            _ => assemble_planes(geo, &strips, &mi, lf.as_ref(), &self.pools, &self.workers)?,
        };
        let planes = Planes::new(geo, samples);
        recycle_strips(strips, &self.pools);
        Ok(Reconstruction {
            frame: Frame::new(*info, planes, Arc::clone(&self.pools)),
            mi,
            seg_ids,
            counts,
            tiles_len,
        })
    }

    /// Backward adaptation (8.4.2): the saved probabilities, moved towards the symbols found in the frame.
    fn adapted_probabilities(&self, h: &FrameHeader, fc: &FrameContext, counts: &Counts) -> Result<FrameContext> {
        let saved = self.st.contexts[h.frame_context_idx as usize].as_ref();
        let saved = saved.ok_or(corrupt("uninitialized probabilities"))?;
        let mut adapted = saved.clone();
        adapt_coef_probs(
            &mut adapted,
            counts,
            h.frame_is_intra,
            self.st.last_frame_type == KEY_FRAME,
        );
        if h.frame_is_intra {
            adapted.tx = fc.tx;
            adapted.skip = fc.skip;
        } else {
            adapt_noncoef_probs(
                &mut adapted,
                counts,
                h.interp_filter == SWITCHABLE,
                h.tx_mode == TX_MODE_SELECT,
                h.allow_high_precision_mv,
            );
        }
        Ok(adapted)
    }
}

/// The data of each tile, by row then column (6.4).
fn split_tiles<'a>(h: &FrameHeader, mut data: &'a [u8]) -> Result<Vec<&'a [u8]>> {
    let count = 1usize << (h.tile_rows_log2 + h.tile_cols_log2);
    let mut tiles = Vec::with_capacity(count);
    for _ in 1..count {
        let size = first_n::<_, 4>(data).ok_or(corrupt("truncated tile size"))?;
        let size = u32::from_be_bytes(*size) as usize;
        data = &data[4..];
        if size > data.len() {
            return Err(corrupt("tile larger than the frame data"));
        }
        let (tile, rest) = data.split_at(size);
        tiles.push(tile);
        data = rest;
    }
    // The last tile has no size.
    tiles.push(data);
    if tiles.iter().any(|tile| tile.is_empty()) {
        return Err(corrupt("empty tile"));
    }
    Ok(tiles)
}

/// The reference frames of an inter frame, with their scale (8.5.2.3).
fn scaled_references<'a, S: Sample>(h: &FrameHeader, slots: &'a Slots) -> [Option<RefUse<'a, S>>; 3] {
    h.ref_frame_idx.map(|slot| {
        let frame = slots[slot as usize].as_deref().filter(|_| !h.frame_is_intra)?;
        if !is_valid_ref_size(&frame.info, h) {
            return None;
        }
        // At most 2 << 14.
        let scale = |reference: u32, current: u32| ((u64::from(reference) << 14) / u64::from(current)) as i32;
        let x_scale = scale(frame.info.width, h.width);
        let y_scale = scale(frame.info.height, h.height);
        Some(RefUse {
            info: &frame.info,
            // The header parser checks that the references have the same bit depth.
            planes: S::planes(frame)?,
            x_scale,
            y_scale,
            x_step: (16 * x_scale) >> 14,
            y_step: (16 * y_scale) >> 14,
        })
    })
}

/// Quantizers per segment (8.6.1).
fn segment_quantizers(h: &FrameHeader, seg: &Segmentation) -> [[[i32; 2]; 2]; 8] {
    let table = ((h.color.bit_depth - 8) >> 1) as usize * 256;
    let dc = |q: i32| DC_QLOOKUP[table + q.clamp(0, 255) as usize];
    let ac = |q: i32| AC_QLOOKUP[table + q.clamp(0, 255) as usize];
    core::array::from_fn(|segment| {
        let mut q = h.base_q_idx as i32;
        if seg.feature_active(segment as u8, SEG_LVL_ALT_Q) {
            let value = seg.feature_data[segment][SEG_LVL_ALT_Q] as i32;
            q = if seg.abs_or_delta_update { value } else { q + value }.clamp(0, 255);
        }
        [
            [dc(q + h.delta_q_y_dc as i32), ac(q)],
            [dc(q + h.delta_q_uv_dc as i32), ac(q + h.delta_q_uv_ac as i32)],
        ]
    })
}

/// Position of the end of the tile data that a frame uses. `end` is this position in the last tile.
fn tiles_end(tiles: &[&[u8]], end: usize) -> usize {
    let before_last = &tiles[..tiles.len() - 1];
    before_last.iter().map(|tile| 4 + tile.len()).sum::<usize>() + end
}

/// Decodes the tiles on this thread into a single strip, and applies the loop filter.
///
/// This goes through the superblocks of the frame from top to bottom, to filter them while they are still in the caches of
/// the processor. A row can only be filtered when the next one is decoded, because the intra predictions use the samples
/// before the filter.
///
/// Also returns the number of bytes of tile data used.
fn decode_and_filter<S: Sample>(
    shared: &FrameShared<'_, S>,
    tiles: &[&[u8]],
    lf: Option<&LfFrame>,
) -> Result<(Vec<Strip<S>>, usize)> {
    let h = shared.h;
    let (mi_rows, mi_cols) = (h.mi_rows as usize, h.mi_cols as usize);
    let mut decoder = TileDecoder::new(shared, 0, mi_cols)?;
    let mut end = 0;
    for (tile_row, tiles) in tiles.chunks_exact(1 << h.tile_cols_log2).enumerate() {
        let mut readers = Vec::with_capacity(tiles.len());
        for tile in tiles {
            readers.push(BoolDecoder::new(tile)?);
        }
        for row in tile_range(tile_row, mi_rows, h.tile_rows_log2).step_by(8) {
            for (tile_col, reader) in readers.iter_mut().enumerate() {
                decoder.decode_row(reader, row, tile_range(tile_col, mi_cols, h.tile_cols_log2))?;
            }
            if let (Some(lf), Some(row)) = (lf, row.checked_sub(8)) {
                let strip = &mut decoder.strip;
                filter_row(&mut strip.planes, strip.strides, &strip.mi, lf, row);
            }
        }
        end = readers.last().map_or(0, BoolDecoder::end);
    }
    if let Some(lf) = lf {
        let strip = &mut decoder.strip;
        filter_row(&mut strip.planes, strip.strides, &strip.mi, lf, (mi_rows - 1) & !7);
    }
    Ok((vec![decoder.strip], tiles_end(tiles, end)))
}

/// Decodes the tiles on several threads, into one strip per tile column.
///
/// Also returns the number of bytes of tile data used.
fn decode_tiles<S: Sample>(
    shared: &FrameShared<'_, S>,
    tiles: &[&[u8]],
    workers: &Workers,
) -> Result<(Vec<Strip<S>>, usize)> {
    let h = shared.h;
    let (mi_rows, mi_cols) = (h.mi_rows as usize, h.mi_cols as usize);
    let tile_cols = 1usize << h.tile_cols_log2;
    let decode_column = |col: usize| -> Result<(Strip<S>, usize)> {
        let columns = tile_range(col, mi_cols, h.tile_cols_log2);
        let mut decoder = TileDecoder::new(shared, columns.start, columns.end)?;
        let mut end = 0;
        for (row, tiles) in tiles.chunks_exact(tile_cols).enumerate() {
            let mut reader = BoolDecoder::new(tiles[col])?;
            for row in tile_range(row, mi_rows, h.tile_rows_log2).step_by(8) {
                decoder.decode_row(&mut reader, row, columns.clone())?;
            }
            end = reader.end();
        }
        Ok((decoder.strip, end))
    };

    // The columns with the most data first, because the frame takes at least the time of the last one.
    let mut order: Vec<usize> = (0..tile_cols).collect();
    let bytes = |col: usize| -> usize { tiles.iter().skip(col).step_by(tile_cols).map(|tile| tile.len()).sum() };
    order.sort_by_key(|&col| core::cmp::Reverse(bytes(col)));
    let next = AtomicUsize::new(0);
    let results: Vec<_> = (0..tile_cols).map(|_| Mutex::new(None)).collect();
    workers.run(tile_cols, &|| loop {
        let next_col = order.get(next.fetch_add(1, Ordering::Relaxed));
        let Some(&col) = next_col else { return };
        let decoded = decode_column(col);
        if decoded.is_err() {
            // The frame is lost: skip the columns that are not started.
            next.store(tile_cols, Ordering::Relaxed);
        }
        *lock(&results[col]) = Some(decoded);
    });
    let mut strips = Vec::with_capacity(tile_cols);
    let mut end = 0;
    let mut missing = false;
    for result in results {
        match result.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(decoded) => {
                let (strip, column_end) = decoded?;
                strips.push(strip);
                end = column_end;
            }
            None => missing = true,
        }
    }
    if missing {
        return Err(corrupt("tile not decoded"));
    }
    Ok((strips, tiles_end(tiles, end)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &[u8] = include_bytes!("../../tests/data/cadeau.ivf");
    const LARGE: &[u8] = include_bytes!("../../tests/data/cadeau-tiles.ivf");

    /// The first packet of an IVF file, a key frame, which replaces all the references.
    fn key_frame(ivf: &[u8]) -> &[u8] {
        let len = u32::from_le_bytes([ivf[32], ivf[33], ivf[34], ivf[35]]) as usize;
        &ivf[44..44 + len]
    }

    /// Number of samples and of mode info in the unused buffers.
    fn pooled(pools: &Pools) -> (usize, usize) {
        (pools.bytes.pooled_len(), pools.positions.pooled_len())
    }

    #[test]
    fn unused_buffers_are_reused() {
        for threads in [1, 4] {
            let mut decoder = FrameDecoder::new(threads, u64::MAX);
            for _ in 0..3 {
                decoder.decode_frame(key_frame(LARGE)).expect("the frame is valid");
            }
            let after_three_frames = pooled(&decoder.pools);
            assert!(after_three_frames.0 >= 1088 * 130, "{threads} threads");
            decoder.decode_frame(key_frame(LARGE)).expect("the frame is valid");
            assert_eq!(pooled(&decoder.pools), after_three_frames, "{threads} threads");
        }
    }

    #[test]
    fn buffers_of_another_size_are_freed() {
        for threads in [1, 4] {
            let mut small_only = FrameDecoder::new(threads, u64::MAX);
            let mut decoder = FrameDecoder::new(threads, u64::MAX);
            let large = decoder.decode_frame(key_frame(LARGE)).expect("the frame is valid");
            decoder.decode_frame(key_frame(LARGE)).expect("the frame is valid");
            let large_pools = Arc::clone(&decoder.pools);

            for _ in 0..3 {
                small_only.decode_frame(key_frame(SMALL)).expect("the frame is valid");
                decoder.decode_frame(key_frame(SMALL)).expect("the frame is valid");
                assert_eq!(pooled(&decoder.pools), pooled(&small_only.pools), "{threads} threads");
                assert_eq!(pooled(&large_pools), (0, 0), "{threads} threads");
            }

            // A frame that the caller kept.
            drop(large);
            assert_eq!(pooled(&decoder.pools), pooled(&small_only.pools), "{threads} threads");
            assert_eq!(pooled(&large_pools), (0, 0), "{threads} threads");
        }
    }

    #[test]
    fn few_buffers_of_released_frames_are_kept() {
        for threads in [1, 4] {
            let mut decoder = FrameDecoder::new(threads, u64::MAX);
            let mut decode = || decoder.decode_frame(key_frame(LARGE)).expect("the frame is valid");
            let frames: Vec<_> = (0..30).map(|_| decode()).collect();
            let geo = Geometry::new(&frames[0].shown.as_ref().expect("the frame is shown").info);
            let frame_len: usize = geo
                .strides
                .iter()
                .zip(geo.heights)
                .map(|(stride, height)| stride * height)
                .sum();

            let before = pooled(&decoder.pools).0;
            drop(frames);
            // All but the last one, which is a reference.
            assert_eq!(pooled(&decoder.pools).0, before + 10 * frame_len, "{threads} threads");
        }
    }

    #[test]
    fn frame_that_outlives_the_decoder_keeps_no_unused_buffer() {
        for threads in [1, 4] {
            let mut decoder = FrameDecoder::new(threads, u64::MAX);
            let frame = decoder.decode_frame(key_frame(LARGE)).expect("the frame is valid");
            decoder.decode_frame(key_frame(LARGE)).expect("the frame is valid");
            let pools = Arc::clone(&decoder.pools);
            drop(decoder);
            assert_eq!(pooled(&pools), (0, 0), "{threads} threads");
            drop(frame);
            assert_eq!(pooled(&pools), (0, 0), "{threads} threads");
        }
    }

    #[test]
    fn samples_of_another_size_need_other_buffers() {
        let mut decoder = FrameDecoder::new(1, u64::MAX);
        let decoded = decoder.decode_frame(key_frame(SMALL)).expect("the frame is valid");
        let info = decoded.shown.expect("the frame is shown").info;
        let with_depth = |bit_depth| Geometry::new(&FrameInfo { bit_depth, ..info });
        assert_ne!(with_depth(8), with_depth(10));
        assert_eq!(with_depth(10), with_depth(12));
    }
}
