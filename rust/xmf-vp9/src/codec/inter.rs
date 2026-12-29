//! Block inter prediction process (8.5.2.4): separable 8-tap sub-sample interpolation with edge
//! clamping, for unscaled (step 16) and scaled references.

use super::frame::Planes;
use super::interpolate::interpolate;
use super::sample::Sample;
use super::tables::SUBPEL_FILTERS;
use crate::view::View;

/// Filter taps of `filter` (0..3) at sub-sample position `frac` (0..15).
#[inline(always)]
fn taps(filter: u8, frac: usize) -> &'static [i16] {
    let o = (filter as usize * 16 + frac) * 8;
    &SUBPEL_FILTERS[o..o + 8]
}

/// Plane `plane` of a reference frame, valid for x <= last_x, y <= last_y. Rows are read through
/// [`Planes::row`] / [`Planes::span`].
pub struct RefPlane<'a, S> {
    pub planes: &'a Planes<S>,
    pub plane: usize,
    pub last_x: i32,
    pub last_y: i32,
}

impl<S: Sample> RefPlane<'_, S> {
    #[inline]
    fn row(&self, y: usize) -> &[S] {
        self.planes.row(self.plane, y)
    }
}

/// Predict a `w` x `h` block whose top-left sample is at `position` (row, column) in 1/16 sample units of the
/// reference, stepping `steps` (16 = unscaled). Output samples go to `out` (stride `os`). `win` must hold at least
/// `(w + 7) * (h + 7)` entries (edge-clamped source window), and `tmp` at least `(h * step_y / 16 + 8) * w` if the
/// reference is scaled.
#[allow(clippy::too_many_arguments)]
pub fn predict<S: Sample>(
    r: &RefPlane<'_, S>,
    position: [i32; 2],
    steps: [i32; 2],
    size: [usize; 2],
    filter: u8,
    max: i32,
    out: &mut [S],
    os: usize,
    tmp: &mut [S],
    win: &mut [S],
) {
    if steps == [16, 16] {
        predict_unscaled(r, position, size, filter, max, out, os, win);
    } else {
        predict_scaled(r, position, steps, size, filter, max, out, os, tmp);
    }
}

/// Copy the (w + 7) x (h + 7) source window starting at (x0 - 3, y0 - 3) with edge clamping.
fn fetch_window<S: Sample>(r: &RefPlane<'_, S>, x0: i32, y0: i32, w: usize, h: usize, win: &mut [S]) -> usize {
    let ws = w + 7;
    for row in 0..h + 7 {
        let yy = (y0 - 3 + row as i32).clamp(0, r.last_y) as usize;
        let src = r.row(yy);
        let dst = &mut win[row * ws..row * ws + ws];
        let xs = x0 - 3;
        if xs >= 0 && xs + ws as i32 - 1 <= r.last_x {
            dst.copy_from_slice(&src[xs as usize..xs as usize + ws]);
        } else {
            for (c, d) in dst.iter_mut().enumerate() {
                *d = src[(xs + c as i32).clamp(0, r.last_x) as usize];
            }
        }
    }
    ws
}

#[allow(clippy::too_many_arguments)]
fn predict_unscaled<S: Sample>(
    r: &RefPlane<'_, S>,
    [y, x]: [i32; 2],
    [w, h]: [usize; 2],
    filter: u8,
    max: i32,
    out: &mut [S],
    os: usize,
    win: &mut [S],
) {
    let (x0, y0) = (x >> 4, y >> 4);
    let fractions = [y & 15, x & 15];
    // Samples that the filters need before and after the block.
    let [(up, down), (left, right)] = fractions.map(|fraction| if fraction == 0 { (0, 0) } else { (3, 4) });
    let is_inside =
        x0 >= left && y0 >= up && x0 + w as i32 + right - 1 <= r.last_x && y0 + h as i32 + down - 1 <= r.last_y;
    // The reference band itself, when it has all these samples.
    let span = if is_inside {
        r.planes
            .span(r.plane, (y0 - up) as usize, (y0 + h as i32 + down) as usize)
    } else {
        None
    };
    let (samples, stride, origin) = match span {
        Some((data, start)) => {
            let stride = r.planes.strides[r.plane];
            (data, stride, start + up as usize * stride + x0 as usize)
        }
        None => {
            let ws = fetch_window(r, x0, y0, w, h, win);
            (&*win, ws, 3 * ws + 3)
        }
    };
    let from = |left: usize, up: usize| View::new(&samples[origin - up * stride - left..], stride);
    interpolate(from, fractions, filter, [w, h], max, out, os);
}

/// General process of 8.5.2.4 (any step).
#[allow(clippy::too_many_arguments)]
fn predict_scaled<S: Sample>(
    r: &RefPlane<'_, S>,
    [y, x]: [i32; 2],
    [step_y, step_x]: [i32; 2],
    [w, h]: [usize; 2],
    filter: u8,
    max: i32,
    out: &mut [S],
    os: usize,
    tmp: &mut [S],
) {
    let ih = ((((h as i32 - 1) * step_y + 15) >> 4) + 8) as usize;
    for row in 0..ih {
        let yy = ((y >> 4) + row as i32 - 3).clamp(0, r.last_y) as usize;
        let src = r.row(yy);
        for c in 0..w {
            let p = x + step_x * c as i32;
            let f = taps(filter, (p & 15) as usize);
            let mut acc = 0i32;
            for t in 0..8 {
                acc += f[t] as i32 * src[((p >> 4) + t as i32 - 3).clamp(0, r.last_x) as usize].into();
            }
            tmp[row * w + c] = S::clip((acc + 64) >> 7, max);
        }
    }
    for rr in 0..h {
        let p = (y & 15) + step_y * rr as i32;
        let f = taps(filter, (p & 15) as usize);
        let base = (p >> 4) as usize;
        for c in 0..w {
            let mut acc = 0i32;
            for t in 0..8 {
                acc += f[t] as i32 * tmp[(base + t) * w + c].into();
            }
            out[rr * os + c] = S::clip((acc + 64) >> 7, max);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::frame::{FrameInfo, Geometry};

    #[test]
    fn scaled_path_with_unit_step_matches_unscaled() {
        let (w, h) = (40usize, 30usize);
        let data: Vec<u16> = (0..w * h).map(|i| ((i * 37 + (i / w) * 11) % 256) as u16).collect();
        let info = FrameInfo {
            width: w as u32,
            height: h as u32,
            ss_x: true,
            ss_y: true,
            bit_depth: 8,
            color_space: 0,
            color_range: false,
            render_width: w as u32,
            render_height: h as u32,
        };
        // Planes are allocated in whole superblocks: copy the test picture into a 64x64 plane.
        let mut full = vec![0u16; 64 * 64];
        for y in 0..h {
            full[y * 64..y * 64 + w].copy_from_slice(&data[y * w..y * w + w]);
        }
        let chroma = vec![0u16; 32 * 32];
        let planes = Planes::whole(&Geometry::new(&info), [full, chroma.clone(), chroma]);
        let r = RefPlane {
            planes: &planes,
            plane: 0,
            last_x: w as i32 - 1,
            last_y: h as i32 - 1,
        };
        let mut tmp = vec![0u16; 80 * 80];
        for filter in 0..4u8 {
            for &(x, y) in &[
                (0, 0),
                (5, 3),
                (16 * 7 + 5, 16 * 9 + 11),
                (-40, -3),
                (16 * 36 + 1, 16 * 25 + 15),
                (16 * 10, 16 * 10 + 8),
            ] {
                for &(bw, bh) in &[(4usize, 4usize), (8, 8), (16, 8)] {
                    let mut a = vec![0u16; bw * bh];
                    let mut b = vec![0u16; bw * bh];
                    let size = [bw, bh];
                    predict_unscaled(&r, [y, x], size, filter, 255, &mut a, bw, &mut [0u16; 71 * 71]);
                    predict_scaled(&r, [y, x], [16, 16], size, filter, 255, &mut b, bw, &mut tmp);
                    assert_eq!(a, b, "filter {filter} pos ({x},{y}) {bw}x{bh}");
                }
            }
        }
    }
}
