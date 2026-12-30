//! Residual syntax (6.4.21 - 6.4.26) with the prediction and reconstruction processes it
//! triggers (8.5, 8.6).

use bytemuck::{cast_slice, cast_slice_mut};

use super::{Blk, RefUse, TileDecoder};
use crate::codec::boolcoder::BoolDecoder;
use crate::codec::frame::Mv;
use crate::codec::inter::{self, RefPlane};
use crate::codec::intra::{EdgeSource, Edges};
use crate::codec::sample::Sample;
use crate::codec::tables::*;
use crate::codec::transform::Residual;
use crate::error::{DecodeError, Result};
use crate::view::{rows_mut, start_of};

/// round_mv_comp_q2 / q4 (8.5.2.1).
fn round_q2(v: i32) -> i32 {
    (if v < 0 { v - 1 } else { v + 1 }) / 2
}
fn round_q4(v: i32) -> i32 {
    (if v < 0 { v - 2 } else { v + 2 }) / 4
}

impl<S: Sample> TileDecoder<'_, S> {
    pub(super) fn residual(&mut self, bd: &mut BoolDecoder<'_>, b: &mut Blk) -> Result<()> {
        let bsize = b.size.max(BLOCK_8X8) as usize;
        let (ssx, ssy) = (self.ss_x, self.ss_y);
        let uv_tx = if b.size < BLOCK_8X8 {
            0
        } else {
            b.tx_size
                .min(MAX_TXSIZE[SS_SIZE_LOOKUP[b.size as usize][ssx][ssy] as usize])
        };
        if b.is_inter {
            self.predict_inter(b)?;
        }
        for plane in 0..3 {
            let tx_sz = if plane > 0 { uv_tx } else { b.tx_size };
            let step = 1usize << tx_sz;
            let (sx, sy) = if plane > 0 { (ssx, ssy) } else { (0, 0) };
            let plane_sz = if plane > 0 {
                SS_SIZE_LOOKUP[bsize][ssx][ssy] as usize
            } else {
                bsize
            };
            let n4w = NUM_4X4_WIDE[plane_sz] as usize;
            let n4h = NUM_4X4_HIGH[plane_sz] as usize;
            let base_x = (b.c * 8) >> sx;
            let base_y = (b.r * 8) >> sy;
            if b.is_inter && b.skip {
                fill_first(&mut self.above_nonzero[plane][base_x >> 2..], n4w, 0);
                fill_first(&mut self.left_nonzero[plane][base_y >> 2..], n4h, 0);
                continue;
            }
            let max_x = (self.mi_cols * 8) >> sx;
            let max_y = (self.mi_rows * 8) >> sy;
            let mut block_idx = 0;
            for y in (0..n4h).step_by(step) {
                for x in (0..n4w).step_by(step) {
                    let start_x = base_x + 4 * x;
                    let start_y = base_y + 4 * y;
                    let mut nonzero = false;
                    if start_x < max_x && start_y < max_y {
                        let tx_type = self.tx_type(b, plane, tx_sz, block_idx);
                        if !b.is_inter {
                            let mode = if plane > 0 {
                                b.uv_mode
                            } else if b.size >= BLOCK_8X8 {
                                b.y_mode
                            } else {
                                b.sub_modes[block_idx]
                            };
                            // Neighbors on the left, above, and above on the right.
                            let neighbors = [b.avail_l || x > 0, b.avail_u || y > 0, x + step < n4w];
                            self.predict_intra(plane, [start_x, start_y], tx_sz, mode, neighbors);
                        }
                        if !b.skip {
                            let (eob, rows) = if self.s.counting {
                                self.tokens::<true>(bd, b, plane, start_x, start_y, tx_sz, tx_type)
                            } else {
                                self.tokens::<false>(bd, b, plane, start_x, start_y, tx_sz, tx_type)
                            };
                            nonzero = eob > 0;
                            b.eob_total += nonzero as u32;
                            if eob > 0 {
                                let (stride, x_off) = (self.strip.strides[plane], self.strip.x_off[plane]);
                                let o = start_y * stride + start_x - x_off;
                                let residual = Residual {
                                    coefs: &self.coefs[..],
                                    tx_size: tx_sz,
                                    tx_type,
                                    is_lossless: self.h.lossless,
                                    end: eob,
                                    rows,
                                };
                                let out = &mut self.strip.planes[plane][o..];
                                S::add_residual(&residual, self.bit_depth, out, stride);
                                let size = 4 << tx_sz;
                                if tx_sz == TX_4X4 {
                                    // With these lengths, it does not need a call.
                                    self.coefs[..16].fill(0);
                                } else if tx_sz == TX_8X8 && eob > size {
                                    self.coefs[..64].fill(0);
                                } else if eob > 2 * size {
                                    self.coefs[..rows * size].fill(0);
                                } else {
                                    for position in &order(tx_sz, tx_type)[..eob] {
                                        self.coefs[usize::from(position.index)] = 0;
                                    }
                                }
                            }
                        }
                    }
                    for (flags, start, end) in [
                        (&mut self.above_nonzero[plane], start_x >> 2, max_x >> 2),
                        (&mut self.left_nonzero[plane], start_y >> 2, max_y >> 2),
                    ] {
                        fill_first(&mut flags[start..], step, nonzero.into());
                        if nonzero && start + step > end {
                            // Outside the frame there are no coefficients.
                            flags[end..start + step].fill(0);
                        }
                    }
                    block_idx += 1;
                }
            }
        }
        Ok(())
    }

    /// Transform type (6.4.25).
    fn tx_type(&self, b: &Blk, plane: usize, tx_sz: u8, block_idx: usize) -> u8 {
        if plane > 0 || tx_sz == TX_32X32 {
            DCT_DCT
        } else if tx_sz == TX_4X4 {
            if self.h.lossless || b.is_inter {
                DCT_DCT
            } else {
                MODE2TXFM[if b.size < BLOCK_8X8 {
                    b.sub_modes[block_idx]
                } else {
                    b.y_mode
                } as usize]
            }
        } else {
            MODE2TXFM[b.y_mode as usize]
        }
    }

    /// tokens (6.4.24): reads and dequantizes the coefficients into `self.coefs`. Returns the end
    /// of block position and the number of leading coefficient rows that may be non-zero.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn tokens<const COUNTING: bool>(
        &mut self,
        reader: &mut BoolDecoder<'_>,
        b: &Blk,
        plane: usize,
        start_x: usize,
        start_y: usize,
        tx_sz: u8,
        tx_type: u8,
    ) -> (usize, usize) {
        let order = order(tx_sz, tx_type);
        let ptype = (plane > 0) as usize;
        let rtype = b.is_inter as usize;
        // By band, then by context.
        let probs: &[[u8; 3]] = &cast_slice(&self.fc.coef[tx_sz as usize][ptype][rtype])[..36];
        let above = is_any_set(&self.above_nonzero[plane][start_x >> 2..], tx_sz);
        let left = is_any_set(&self.left_nonzero[plane][start_y >> 2..], tx_sz);
        let q = self.s.seg_q[b.seg_id as usize][ptype].map(i64::from);
        let dq_shift = (tx_sz == TX_32X32) as u32;
        let pareto = pareto_full();
        let bit_depth = self.bit_depth;
        let mut max_pos = 0usize;
        let mut check_eob = true;
        let energies = &mut *self.token_cache;
        let coefs = &mut *self.coefs;
        let counts = &mut self.strip.counts;
        let more_counts: &mut [[u32; 2]] =
            &mut cast_slice_mut(&mut counts.more_coefs[tx_sz as usize][ptype][rtype])[..36];
        let token_counts: &mut [[u32; 3]] = &mut cast_slice_mut(&mut counts.token[tx_sz as usize][ptype][rtype])[..36];
        // The compiler only keeps a local variable in registers.
        let mut bd = reader.clone();
        let mut end = order.len();
        for (c, position) in order.iter().enumerate() {
            let pos = usize::from(position.index) & 1023;
            let set = if c == 0 {
                usize::from(above) + usize::from(left)
            } else {
                position.set(energies)
            };
            let p = &probs[set];
            if check_eob {
                let more = bd.read_branch(p[0]);
                if COUNTING {
                    more_counts[set][usize::from(more)] += 1;
                }
                if !more {
                    end = c;
                    break;
                }
            }
            if !bd.read_branch(p[1]) {
                energies[pos] = 0;
                if COUNTING {
                    token_counts[set][0] += 1;
                }
                check_eob = false;
                continue;
            }
            check_eob = true;
            let is_large = bd.read_branch(p[2]);
            if COUNTING {
                token_counts[set][1 + usize::from(is_large)] += 1;
            }
            let (energy, coef) = if is_large {
                let token = read_large_token(&mut bd, &pareto[usize::from(p[2].max(1)) - 1]);
                (ENERGY_CLASS[token], read_value(&mut bd, token, bit_depth))
            } else {
                (ENERGY_CLASS[1], 1)
            };
            energies[pos] = energy;
            let sign = bd.read_even();
            let d = ((coef * q[usize::from(pos > 0)]) >> dq_shift) as i32;
            // The opposite if there is a sign.
            coefs[pos] = (d ^ -i32::from(sign)).wrapping_add(i32::from(sign));
            max_pos = max_pos.max(pos);
        }
        *reader = bd;
        (end, (max_pos >> (2 + tx_sz)) + 1)
    }

    /// Intra prediction process (8.5.1) for one transform block.
    fn predict_intra(
        &mut self,
        plane: usize,
        [x, y]: [usize; 2],
        tx_size: u8,
        mode: u8,
        [has_left, has_above, has_right]: [bool; 3],
    ) {
        let (sx, sy) = if plane > 0 { (self.ss_x, self.ss_y) } else { (0, 0) };
        let (stride, x_off) = (self.strip.strides[plane], self.strip.x_off[plane]);
        let samples = &mut self.strip.planes[plane];
        let origin = y * stride + x - x_off;
        let source = EdgeSource {
            samples,
            stride,
            origin,
            has_above,
            has_left,
            has_right,
            columns: ((self.mi_cols * 8) >> sx) - x,
            rows: ((self.mi_rows * 8) >> sy) - y,
        };
        let mut edges = Edges::missing((1 << self.bit_depth) - 1);
        edges.load(&source, 4 << tx_size, mode);
        let out = &mut samples[origin..];
        match tx_size {
            TX_4X4 => edges.predict::<4>(mode, out, stride),
            TX_8X8 => edges.predict::<8>(mode, out, stride),
            TX_16X16 => edges.predict::<16>(mode, out, stride),
            _ => edges.predict::<32>(mode, out, stride),
        }
    }

    /// Inter prediction process (8.5.2) for all the planes of a block.
    fn predict_inter(&mut self, b: &Blk) -> Result<()> {
        let shared = self.s;
        let lists = if b.ref_frame[1] > INTRA_FRAME { 2 } else { 1 };
        for list in 0..lists {
            let reference = (b.ref_frame[list] - 1).clamp(0, 2) as usize;
            let Some(reference) = &shared.refs[reference] else {
                return Err(DecodeError::Unsupported("invalid reference frame size"));
            };
            let size = b.size.max(BLOCK_8X8);
            let mvs = &b.block_mvs[list];
            // The vectors of large blocks: that of the luma, and the one for both planes of the chroma.
            let vectors = [0, 1].map(|plane| self.limited_mv(b, mvs[0], plane));
            for plane in 0..3 {
                let (sx, sy) = if plane > 0 { (self.ss_x, self.ss_y) } else { (0, 0) };
                let position = [(b.c * 8) >> sx, (b.r * 8) >> sy];
                let size = usize::from(SS_SIZE_LOOKUP[usize::from(size)][sx][sy]);
                let (columns, rows) = (usize::from(NUM_4X4_WIDE[size]), usize::from(NUM_4X4_HIGH[size]));
                if b.size >= BLOCK_8X8 {
                    // Nothing uses the rows below the last MI.
                    let height = (4 * rows).min(((self.mi_rows * 8) >> sy) - position[1]);
                    let mv = vectors[plane.min(1)];
                    self.predict_from(
                        reference,
                        list,
                        plane,
                        mv,
                        position,
                        [4 * columns, height],
                        b.interp_filter,
                    );
                    continue;
                }
                for y in 0..rows {
                    for x in 0..columns {
                        let mv = self.limited_mv(b, self.selected_mv(mvs, plane, y * columns + x), plane);
                        let position = [position[0] + 4 * x, position[1] + 4 * y];
                        self.predict_from(reference, list, plane, mv, position, [4, 4], b.interp_filter);
                    }
                }
            }
        }
        Ok(())
    }

    /// Motion vector selection process (8.5.2.1), for one of the parts of a block below 8x8.
    #[inline(always)]
    fn selected_mv(&self, mvs: &[Mv; 4], plane: usize, block_idx: usize) -> Mv {
        if plane == 0 {
            return mvs[block_idx];
        }
        // The average of the vectors of the luma blocks at the same place.
        let sum = |blocks: &[usize]| {
            let sum = |component: fn(&Mv) -> i16| blocks.iter().map(|&i| i32::from(component(&mvs[i]))).sum::<i32>();
            [sum(|mv| mv.row()), sum(|mv| mv.col())]
        };
        let ([row, col], round): (_, fn(i32) -> i32) = match (self.ss_x, self.ss_y) {
            (0, 0) => return mvs[block_idx],
            (0, _) => (sum(&[block_idx, block_idx + 2]), round_q2),
            (_, 0) => (sum(&[block_idx, block_idx + 1]), round_q2),
            _ => (sum(&[0, 1, 2, 3]), round_q4),
        };
        Mv::new(round(row), round(col))
    }

    /// Motion vector clamping (8.5.2.2). The result is in 1/16 samples: row, column.
    #[inline(always)]
    fn limited_mv(&self, b: &Blk, mv: Mv, plane: usize) -> [i32; 2] {
        let (sx, sy) = if plane > 0 { (self.ss_x, self.ss_y) } else { (0, 0) };
        let limited = |mv: i16, first: usize, blocks: u8, count: usize, shift: usize| {
            let (first, blocks) = (first as i32, i32::from(blocks));
            let to_start = -(first * 8 * 16) >> shift;
            let to_end = ((count as i32 - blocks - first) * 8 * 16) >> shift;
            let border = (INTERP_EXTEND + ((blocks * 8) >> shift)) << 4;
            let start = to_start - border;
            ((2 * i32::from(mv)) >> shift).clamp(start, (to_end + border - 16).max(start))
        };
        [
            limited(mv.row(), b.r, NUM_8X8_HIGH[usize::from(b.size)], self.mi_rows, sy),
            limited(mv.col(), b.c, NUM_8X8_WIDE[usize::from(b.size)], self.mi_cols, sx),
        ]
    }

    /// Predicts a block from one of its references. The second prediction is averaged with the first one.
    #[allow(clippy::too_many_arguments)]
    fn predict_from(
        &mut self,
        rf: &RefUse<'_, S>,
        list: usize,
        plane: usize,
        [row, col]: [i32; 2],
        [x, y]: [usize; 2],
        size: [usize; 2],
        filter: u8,
    ) {
        let (sx, sy) = if plane > 0 { (self.ss_x, self.ss_y) } else { (0, 0) };
        let rp = RefPlane {
            planes: rf.planes,
            plane,
            last_x: ((rf.info.width as i32 + sx as i32) >> sx) - 1,
            last_y: ((rf.info.height as i32 + sy as i32) >> sy) - 1,
        };
        let (out, stride) = if list == 0 {
            let (stride, x_off) = (self.strip.strides[plane], self.strip.x_off[plane]);
            (&mut self.strip.planes[plane][y * stride + x - x_off..], stride)
        } else {
            (&mut *self.pred, size[0])
        };
        let max = (1 << self.bit_depth) - 1;
        if !rf.is_scaled() {
            let start = [((y as i32) << 4) + row, ((x as i32) << 4) + col];
            inter::predict_unscaled(&rp, start, size, filter, max, out, stride, &mut self.mc_win);
        } else {
            // Motion vector scaling (8.5.2.3).
            let scaled = |position: usize, shift: usize, mv: i32, scale: i32| {
                let scale = i64::from(scale);
                let base = (position as i64 * scale) >> 14;
                let fraction = ((16 * (position << shift) as i64 * scale) >> 14) & 15;
                ((base << 4) + ((i64::from(mv) * scale) >> 14) + fraction) as i32
            };
            let start = [scaled(y, sy, row, rf.y_scale), scaled(x, sx, col, rf.x_scale)];
            let steps = [rf.y_step, rf.x_step];
            inter::predict_scaled(&rp, start, steps, size, filter, max, out, stride, &mut self.mc_tmp);
        }
        if list > 0 {
            let (stride, x_off) = (self.strip.strides[plane], self.strip.x_off[plane]);
            let out = &mut self.strip.planes[plane][y * stride + x - x_off..];
            average_blocks(out, stride, &self.pred, size);
        }
    }
}

/// Averages the samples of a block with those of `second`, whose rows follow each other.
#[inline(never)]
fn average_blocks<S: Sample>(samples: &mut [S], stride: usize, second: &[S], [width, height]: [usize; 2]) {
    for (row, second) in rows_mut(samples, stride, height).zip(second.chunks_exact(width)) {
        for (sample, &second) in row.iter_mut().zip(second) {
            *sample = S::average(*sample, second);
        }
    }
}

/// Sets the first values. `len` is a power of two up to 16. As the compiler knows the lengths, there is no loop or call.
#[inline(always)]
pub(super) fn fill_first(values: &mut [u8], len: usize, value: u8) {
    match len {
        1 => values[0] = value,
        2 => values[..2].fill(value),
        4 => values[..4].fill(value),
        8 => values[..8].fill(value),
        _ => values[..16].fill(value),
    }
}

/// Whether one of the flags for the length of a transform is set.
#[inline(always)]
fn is_any_set(flags: &[u8], tx_size: u8) -> bool {
    match tx_size {
        TX_4X4 => flags[0] != 0,
        TX_8X8 => *start_of(flags) != [0; 2],
        TX_16X16 => *start_of(flags) != [0; 4],
        _ => *start_of(flags) != [0; 8],
    }
}

/// Reads the rest of a token for a value of 2 or more.
#[inline(always)]
fn read_large_token(bd: &mut BoolDecoder<'_>, probs: &[u8; 8]) -> usize {
    if !bd.read_branch(probs[0]) {
        if !bd.read_branch(probs[1]) {
            2
        } else {
            3 + usize::from(bd.read_bool(probs[2]))
        }
    } else if !bd.read_branch(probs[3]) {
        5 + usize::from(bd.read_bool(probs[4]))
    } else if !bd.read_branch(probs[5]) {
        7 + usize::from(bd.read_bool(probs[6]))
    } else {
        9 + usize::from(bd.read_bool(probs[7]))
    }
}

/// Reads the bits of a value that its token does not give (read_coef, 6.4.26).
#[inline(always)]
fn read_value(bd: &mut BoolDecoder<'_>, token: usize, bit_depth: u8) -> i64 {
    let (category, bits, base) = EXTRA_BITS[token];
    let mut extra = 0;
    if token == 10 {
        for _ in 8..bit_depth {
            extra = extra * 2 + i64::from(bd.read_bool(255));
        }
    }
    for &prob in &CAT_PROBS[usize::from(category)][..usize::from(bits)] {
        extra = extra * 2 + i64::from(bd.read_bool(prob));
    }
    i64::from(base) + extra
}
