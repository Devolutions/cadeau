//! Complex FFT of 60, 120, 240 or 480 points.
//!
//! The butterflies are those of libopus, to give the same bits, but they work on four values at once.

use wide::f32x4;

const MAX_LEN: usize = 480;

/// Complex numbers, with the real and the imaginary parts apart.
#[derive(Clone, Debug)]
pub(crate) struct Complexes {
    re: [f32x4; MAX_LEN / 4],
    im: [f32x4; MAX_LEN / 4],
}

impl Complexes {
    pub(crate) fn new() -> Self {
        Self {
            re: [f32x4::ZERO; MAX_LEN / 4],
            im: [f32x4::ZERO; MAX_LEN / 4],
        }
    }

    #[inline]
    pub(crate) fn parts(&self) -> (&[f32], &[f32]) {
        (bytemuck::cast_slice(&self.re), bytemuck::cast_slice(&self.im))
    }

    #[inline]
    pub(crate) fn parts_mut(&mut self) -> (&mut [f32], &mut [f32]) {
        (
            bytemuck::cast_slice_mut(&mut self.re),
            bytemuck::cast_slice_mut(&mut self.im),
        )
    }
}

/// Four twiddle factors, or numbers.
type Factor = (f32x4, f32x4);

#[inline(always)]
fn mul(a: Factor, b: Factor) -> Factor {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

#[inline(always)]
fn add(a: Factor, b: Factor) -> Factor {
    (a.0 + b.0, a.1 + b.1)
}

#[inline(always)]
fn sub(a: Factor, b: Factor) -> Factor {
    (a.0 - b.0, a.1 - b.1)
}

/// The butterflies of one size that follow the first ones, with factors for each vector.
#[derive(Debug)]
enum Stage {
    Two,
    Three(Vec<[Factor; 2]>),
    Four(Vec<[Factor; 3]>),
    Five(Vec<[Factor; 4]>),
}

#[derive(Debug)]
pub(crate) struct Fft {
    len: usize,
    /// Factor that the forward transforms apply first.
    pub(crate) scale: f32,
    /// Where each input goes.
    pub(crate) order: Vec<u16>,
    stages: Vec<Stage>,
    /// Factors of the butterflies of three and five.
    third: f32,
    fifths: [[f32; 2]; 2],
}

fn stage_factors<const N: usize>(twiddles: &[[f32; 2]], len: usize, stride: usize) -> Vec<[Factor; N]> {
    (0..len / 4)
        .map(|vector| {
            let mut factors = [(f32x4::ZERO, f32x4::ZERO); N];
            for (i, factor) in factors.iter_mut().enumerate() {
                let lane = |lane: usize, part: usize| twiddles[(vector * 4 + lane) * stride * (i + 1)][part];
                *factor = (
                    f32x4::new([lane(0, 0), lane(1, 0), lane(2, 0), lane(3, 0)]),
                    f32x4::new([lane(0, 1), lane(1, 1), lane(2, 1), lane(3, 1)]),
                );
            }
            factors
        })
        .collect()
}

impl Fft {
    /// `twiddles` are the 480 roots of unity.
    pub(crate) fn new(len: usize, twiddles: &[[f32; 2]]) -> Self {
        let radices: &[usize] = match len {
            480 => &[5, 3, 4, 2, 4],
            240 => &[5, 3, 4, 4],
            120 => &[5, 3, 2, 4],
            _ => &[5, 3, 4],
        };
        // The digits of the index of an input, in the order of the radices, give its position.
        let order = (0..len)
            .map(|index| {
                let (mut rest, mut width, mut position) = (index, len, 0);
                for &radix in radices {
                    width /= radix;
                    position += rest % radix * width;
                    rest /= radix;
                }
                position as u16
            })
            .collect();
        let mut stages = Vec::new();
        // Length of the parts that a stage puts together. The first stage makes parts of four.
        let mut width = 4;
        for &radix in radices[..radices.len() - 1].iter().rev() {
            let stride = twiddles.len() / (width * radix);
            stages.push(match radix {
                2 => Stage::Two,
                3 => Stage::Three(stage_factors(twiddles, width, stride)),
                4 => Stage::Four(stage_factors(twiddles, width, stride)),
                _ => Stage::Five(stage_factors(twiddles, width, stride)),
            });
            width *= radix;
        }
        Self {
            len,
            scale: (1.0 / len as f64) as f32,
            order,
            stages,
            third: twiddles[160][1],
            fifths: [twiddles[96], twiddles[192]],
        }
    }

    /// Transforms numbers that were put in [`Self::order`].
    pub(crate) fn run(&self, data: &mut Complexes) {
        let re = &mut data.re[..self.len / 4];
        let im = &mut data.im[..self.len / 4];
        first_stage(re, im);
        let mut width = 1;
        for stage in &self.stages {
            match stage {
                Stage::Two => {
                    two(re, im);
                    width *= 2;
                }
                Stage::Three(factors) => {
                    for (re, im) in re.chunks_exact_mut(3 * width).zip(im.chunks_exact_mut(3 * width)) {
                        three(re, im, factors, self.third);
                    }
                    width *= 3;
                }
                Stage::Four(factors) => {
                    for (re, im) in re.chunks_exact_mut(4 * width).zip(im.chunks_exact_mut(4 * width)) {
                        four(re, im, factors);
                    }
                    width *= 4;
                }
                Stage::Five(factors) => {
                    five(re, im, factors, self.fifths);
                    width *= 5;
                }
            }
        }
    }
}

/// Butterflies of four without factors. Each vector has the four numbers of one butterfly.
fn first_stage(re: &mut [f32x4], im: &mut [f32x4]) {
    for (re, im) in re.iter_mut().zip(im) {
        let [r0, r1, r2, r3] = re.to_array();
        let [i0, i1, i2, i3] = im.to_array();
        let (dr, di) = (r0 - r2, i0 - i2);
        let (sr, si) = (r0 + r2, i0 + i2);
        let (tr, ti) = (r1 + r3, i1 + i3);
        let (ur, ui) = (r1 - r3, i1 - i3);
        *re = f32x4::new([sr + tr, dr + ui, sr - tr, dr - ui]);
        *im = f32x4::new([si + ti, di - ur, si - ti, di + ur]);
    }
}

/// Butterflies of two, on two vectors.
fn two(re: &mut [f32x4], im: &mut [f32x4]) {
    const HALF_ROOT: f32 = 0.707_106_77;
    for (re, im) in re.chunks_exact_mut(2).zip(im.chunks_exact_mut(2)) {
        let [r0, r1, r2, r3] = re[1].to_array();
        let [i0, i1, i2, i3] = im[1].to_array();
        let tr = f32x4::new([r0, (r1 + i1) * HALF_ROOT, i2, (i3 - r3) * HALF_ROOT]);
        let ti = f32x4::new([i0, (i1 - r1) * HALF_ROOT, -r2, -(i3 + r3) * HALF_ROOT]);
        re[1] = re[0] - tr;
        im[1] = im[0] - ti;
        re[0] += tr;
        im[0] += ti;
    }
}

fn three(re: &mut [f32x4], im: &mut [f32x4], factors: &[[Factor; 2]], third: f32) {
    let len = factors.len();
    let (re0, re) = re.split_at_mut(len);
    let (re1, re2) = re.split_at_mut(len);
    let (im0, im) = im.split_at_mut(len);
    let (im1, im2) = im.split_at_mut(len);
    let (re2, im2) = (&mut re2[..len], &mut im2[..len]);
    let (half, third) = (f32x4::splat(0.5), f32x4::splat(third));
    for i in 0..len {
        let a = mul((re1[i], im1[i]), factors[i][0]);
        let b = mul((re2[i], im2[i]), factors[i][1]);
        let s = add(a, b);
        let d = sub(a, b);
        let m = (re0[i] - s.0 * half, im0[i] - s.1 * half);
        let d = (d.0 * third, d.1 * third);
        re0[i] += s.0;
        im0[i] += s.1;
        re2[i] = m.0 + d.1;
        im2[i] = m.1 - d.0;
        re1[i] = m.0 - d.1;
        im1[i] = m.1 + d.0;
    }
}

fn four(re: &mut [f32x4], im: &mut [f32x4], factors: &[[Factor; 3]]) {
    let len = factors.len();
    let (re01, re23) = re.split_at_mut(2 * len);
    let (re0, re1) = re01.split_at_mut(len);
    let (re2, re3) = re23.split_at_mut(len);
    let (im01, im23) = im.split_at_mut(2 * len);
    let (im0, im1) = im01.split_at_mut(len);
    let (im2, im3) = im23.split_at_mut(len);
    let (re1, im1, re3, im3) = (&mut re1[..len], &mut im1[..len], &mut re3[..len], &mut im3[..len]);
    for i in 0..len {
        let a = mul((re1[i], im1[i]), factors[i][0]);
        let b = mul((re2[i], im2[i]), factors[i][1]);
        let c = mul((re3[i], im3[i]), factors[i][2]);
        let start = (re0[i], im0[i]);
        let d = sub(start, b);
        let e = add(start, b);
        let s = add(a, c);
        let t = sub(a, c);
        (re2[i], im2[i]) = sub(e, s);
        (re0[i], im0[i]) = add(e, s);
        (re1[i], im1[i]) = (d.0 + t.1, d.1 - t.0);
        (re3[i], im3[i]) = (d.0 - t.1, d.1 + t.0);
    }
}

fn five(re: &mut [f32x4], im: &mut [f32x4], factors: &[[Factor; 4]], [ya, yb]: [[f32; 2]; 2]) {
    let len = factors.len();
    let (re01, re234) = re.split_at_mut(2 * len);
    let (re0, re1) = re01.split_at_mut(len);
    let (re2, re34) = re234.split_at_mut(len);
    let (re3, re4) = re34.split_at_mut(len);
    let (im01, im234) = im.split_at_mut(2 * len);
    let (im0, im1) = im01.split_at_mut(len);
    let (im2, im34) = im234.split_at_mut(len);
    let (im3, im4) = im34.split_at_mut(len);
    let (re1, im1, re4, im4) = (&mut re1[..len], &mut im1[..len], &mut re4[..len], &mut im4[..len]);
    let ya = ya.map(f32x4::splat);
    let yb = yb.map(f32x4::splat);
    for i in 0..len {
        let x0 = (re0[i], im0[i]);
        let x1 = mul((re1[i], im1[i]), factors[i][0]);
        let x2 = mul((re2[i], im2[i]), factors[i][1]);
        let x3 = mul((re3[i], im3[i]), factors[i][2]);
        let x4 = mul((re4[i], im4[i]), factors[i][3]);
        let s14 = add(x1, x4);
        let d14 = sub(x1, x4);
        let s23 = add(x2, x3);
        let d23 = sub(x2, x3);
        (re0[i], im0[i]) = add(x0, add(s14, s23));
        let a = add(x0, (s14.0 * ya[0] + s23.0 * yb[0], s14.1 * ya[0] + s23.1 * yb[0]));
        let b = (d14.1 * ya[1] + d23.1 * yb[1], d14.0 * ya[1] + d23.0 * yb[1]);
        (re1[i], im1[i]) = (a.0 - b.0, a.1 + b.1);
        (re4[i], im4[i]) = (a.0 + b.0, a.1 - b.1);
        let a = add(x0, (s14.0 * yb[0] + s23.0 * ya[0], s14.1 * yb[0] + s23.1 * ya[0]));
        let b = (d23.1 * ya[1] - d14.1 * yb[1], d14.0 * yb[1] - d23.0 * ya[1]);
        (re2[i], im2[i]) = add(a, b);
        (re3[i], im3[i]) = sub(a, b);
    }
}
