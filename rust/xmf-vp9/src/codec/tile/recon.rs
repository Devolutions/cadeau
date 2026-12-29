//! Residual syntax (6.4.21 - 6.4.26) with the prediction and reconstruction processes it
//! triggers (8.5, 8.6).

use bytemuck::{cast_slice, cast_slice_mut};

use super::{Blk, TileDecoder};
use crate::codec::boolcoder::BoolDecoder;
use crate::codec::frame::Mv;
use crate::codec::inter::{self, RefPlane};
use crate::codec::intra::{EdgeSource, Edges};
use crate::codec::sample::Sample;
use crate::codec::tables::*;
use crate::codec::transform::Residual;
use crate::error::{DecodeError, Result};
use crate::view::rows_mut;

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
            if b.is_inter {
                if b.size < BLOCK_8X8 {
                    for y in 0..n4h {
                        for x in 0..n4w {
                            self.predict_inter(b, plane, base_x + 4 * x, base_y + 4 * y, 4, 4, y * n4w + x)?;
                        }
                    }
                } else {
                    self.predict_inter(b, plane, base_x, base_y, n4w * 4, n4h * 4, 0)?;
                }
            }
            if b.is_inter && b.skip {
                self.set_nonzero(plane, [base_x >> 2, base_y >> 2], [n4w, n4h], false);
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
                            let (eob, rows) = self.tokens(bd, b, plane, start_x, start_y, tx_sz, tx_type);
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
                                    // This one does not need a call.
                                    self.coefs[..16].fill(0);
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
                    self.set_nonzero(plane, [start_x >> 2, start_y >> 2], [step, step], nonzero);
                    block_idx += 1;
                }
            }
        }
        Ok(())
    }

    /// Keeps whether blocks of 4x4 samples have coefficients, for the contexts of the next blocks.
    #[inline]
    fn set_nonzero(&mut self, plane: usize, [x4, y4]: [usize; 2], [width, height]: [usize; 2], nonzero: bool) {
        let set = |contexts: &mut [u8], start: usize, len: usize| {
            let end = (start + len).min(contexts.len());
            // Most blocks are small, and not worth a call.
            for context in &mut contexts[start.min(end)..end] {
                *context = nonzero as u8;
            }
        };
        set(&mut self.above_nonzero[plane], x4, width);
        set(&mut self.left_nonzero[plane], y4, height);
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
    fn tokens(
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
        let (sx, sy) = if plane > 0 { (self.ss_x, self.ss_y) } else { (0, 0) };
        let max_x4 = (2 * self.mi_cols) >> sx;
        let max_y4 = (2 * self.mi_rows) >> sy;
        let n = 1usize << tx_sz;
        let (x4, y4) = (start_x >> 2, start_y >> 2);
        let mut above = 0u8;
        let mut left = 0u8;
        for i in 0..n {
            if x4 + i < max_x4 {
                above |= self.above_nonzero[plane][x4 + i];
            }
            if y4 + i < max_y4 {
                left |= self.left_nonzero[plane][y4 + i];
            }
        }
        let q = self.s.seg_q[b.seg_id as usize][ptype].map(i64::from);
        let dq_shift = (tx_sz == TX_32X32) as u32;
        let pareto = pareto_full();
        let counting = self.s.counting;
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
                usize::from(above + left)
            } else {
                position.set(energies)
            };
            let p = &probs[set];
            if check_eob {
                let more = bd.read_branch(p[0]);
                if counting {
                    more_counts[set][usize::from(more)] += 1;
                }
                if !more {
                    end = c;
                    break;
                }
            }
            if !bd.read_branch(p[1]) {
                energies[pos] = 0;
                if counting {
                    token_counts[set][0] += 1;
                }
                check_eob = false;
                continue;
            }
            check_eob = true;
            let is_large = bd.read_branch(p[2]);
            if counting {
                token_counts[set][1 + usize::from(is_large)] += 1;
            }
            let (energy, coef) = if is_large {
                let token = read_large_token(&mut bd, &pareto[usize::from(p[2].max(1)) - 1]);
                (ENERGY_CLASS[token], read_value(&mut bd, token, bit_depth))
            } else {
                (ENERGY_CLASS[1], 1)
            };
            energies[pos] = energy;
            let sign = bd.read_bool(128);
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
        let edges = Edges::new(&source, 4 << tx_size, (1 << self.bit_depth) - 1);
        let out = &mut samples[origin..];
        match tx_size {
            TX_4X4 => edges.predict::<4>(mode, out, stride),
            TX_8X8 => edges.predict::<8>(mode, out, stride),
            TX_16X16 => edges.predict::<16>(mode, out, stride),
            _ => edges.predict::<32>(mode, out, stride),
        }
    }

    /// Inter prediction process (8.5.2) for one block region.
    #[allow(clippy::too_many_arguments)]
    fn predict_inter(
        &mut self,
        b: &Blk,
        plane: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        block_idx: usize,
    ) -> Result<()> {
        let is_compound = b.ref_frame[1] > INTRA_FRAME;
        let (sx, sy) = if plane > 0 { (self.ss_x, self.ss_y) } else { (0, 0) };
        let (stride, x_off) = (self.strip.strides[plane], self.strip.x_off[plane]);
        let dst = &mut self.strip.planes[plane][y * stride + x - x_off..];
        // Nothing uses the rows below the last MI.
        let height = h.min(((self.mi_rows * 8) >> sy) - y);
        for rl in 0..=usize::from(is_compound) {
            // Motion vector selection (8.5.2.1).
            let bm = &b.block_mvs[rl];
            let mv = if plane == 0 || b.size >= BLOCK_8X8 || (sx == 0 && sy == 0) {
                bm[block_idx]
            } else if sx == 0 && sy == 1 {
                Mv::new(
                    round_q2(bm[block_idx].row as i32 + bm[block_idx + 2].row as i32),
                    round_q2(bm[block_idx].col as i32 + bm[block_idx + 2].col as i32),
                )
            } else if sx == 1 && sy == 0 {
                Mv::new(
                    round_q2(bm[block_idx].row as i32 + bm[block_idx + 1].row as i32),
                    round_q2(bm[block_idx].col as i32 + bm[block_idx + 1].col as i32),
                )
            } else {
                let sr: i32 = bm.iter().map(|m| m.row as i32).sum();
                let sc: i32 = bm.iter().map(|m| m.col as i32).sum();
                Mv::new(round_q4(sr), round_q4(sc))
            };
            // Motion vector clamping (8.5.2.2).
            let bh = NUM_8X8_HIGH[b.size as usize] as i32;
            let bw = NUM_8X8_WIDE[b.size as usize] as i32;
            let (r, c) = (b.r as i32, b.c as i32);
            let to_top = (-(r * 8 * 16)) >> sy;
            let to_bottom = (((self.mi_rows as i32 - bh - r) * 8) * 16) >> sy;
            let to_left = (-(c * 8 * 16)) >> sx;
            let to_right = (((self.mi_cols as i32 - bw - c) * 8) * 16) >> sx;
            let spel_left = (INTERP_EXTEND + ((bw * 8) >> sx)) << 4;
            let spel_right = spel_left - 16;
            let spel_top = (INTERP_EXTEND + ((bh * 8) >> sy)) << 4;
            let spel_bottom = spel_top - 16;
            let cmv_row =
                ((2 * mv.row as i32) >> sy).clamp(to_top - spel_top, (to_bottom + spel_bottom).max(to_top - spel_top));
            let cmv_col = ((2 * mv.col as i32) >> sx)
                .clamp(to_left - spel_left, (to_right + spel_right).max(to_left - spel_left));
            let ri = (b.ref_frame[rl] - 1).clamp(0, 2) as usize;
            let Some(rf) = &self.s.refs[ri] else {
                return Err(DecodeError::Unsupported("invalid reference frame size"));
            };
            // Motion vector scaling (8.5.2.3).
            let (x_scale, y_scale) = (rf.x_scale as i64, rf.y_scale as i64);
            let (start_x, start_y, step_x, step_y) = if rf.x_step == 16 && rf.y_step == 16 && !rf.is_scaled() {
                (((x as i32) << 4) + cmv_col, ((y as i32) << 4) + cmv_row, 16, 16)
            } else {
                let base_x = (x as i64 * x_scale) >> 14;
                let base_y = (y as i64 * y_scale) >> 14;
                let luma_x = (x << sx) as i64;
                let luma_y = (y << sy) as i64;
                let frac_x = ((16 * luma_x * x_scale) >> 14) & 15;
                let frac_y = ((16 * luma_y * y_scale) >> 14) & 15;
                let dx = ((cmv_col as i64 * x_scale) >> 14) + frac_x;
                let dy = ((cmv_row as i64 * y_scale) >> 14) + frac_y;
                (
                    ((base_x << 4) + dx) as i32,
                    ((base_y << 4) + dy) as i32,
                    rf.x_step,
                    rf.y_step,
                )
            };
            let rp = RefPlane {
                planes: rf.planes,
                plane,
                last_x: ((rf.info.width as i32 + sx as i32) >> sx) - 1,
                last_y: ((rf.info.height as i32 + sy as i32) >> sy) - 1,
            };
            // The second prediction of a compound block is averaged with the first one.
            let (out, out_stride) = if rl == 0 {
                (&mut *dst, stride)
            } else {
                (&mut *self.pred, w)
            };
            inter::predict(
                &rp,
                [start_y, start_x],
                [step_y, step_x],
                [w, height],
                b.interp_filter,
                (1 << self.bit_depth) - 1,
                out,
                out_stride,
                &mut self.mc_tmp,
                &mut self.mc_win,
            );
        }
        if is_compound {
            for (row, second) in rows_mut(dst, stride, height).zip(self.pred.chunks_exact(w)) {
                for (d, &s) in row.iter_mut().zip(second) {
                    *d = S::average(*d, s);
                }
            }
        }
        Ok(())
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
