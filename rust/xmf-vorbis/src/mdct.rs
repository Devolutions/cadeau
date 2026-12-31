//! The transform from a spectrum to samples.
//!
//! This computes the same as `mdct_backward` of libvorbis, with the same operations in the same order, so that the results have
//! the same bits. But the values are at other places, so that vectors of four can compute them:
//!
//! - The real and the imaginary parts are apart.
//! - Each step writes its results where the next one reads them in order (this is the transform of Stockham). In libvorbis, the
//!   results stay where the values were, and a last step sorts them.

use std::f64::consts::PI;
use std::ops::{Add, Mul, Sub};

use wide::f32x4;

use crate::vector::{as_vectors, as_vectors_mut, reverse};

/// Complex numbers, with the real parts and the imaginary parts apart.
#[derive(Clone, Debug, Default)]
struct Complex {
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Complex {
    fn zeros(len: usize) -> Self {
        Self {
            re: vec![0.0; len],
            im: vec![0.0; len],
        }
    }

    fn collect(len: usize, value: impl Fn(usize) -> (f64, f64)) -> Self {
        let (re, im) = (0..len).map(value).map(|(re, im)| (re as f32, im as f32)).unzip();
        Self { re, im }
    }
}

/// Memory for the values between two steps, for one size of blocks.
#[derive(Clone, Debug)]
pub(crate) struct Scratch {
    from: Complex,
    to: Complex,
}

impl Scratch {
    pub(crate) fn new(block: usize) -> Self {
        Self {
            from: Complex::zeros(block / 4),
            to: Complex::zeros(block / 4),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Mdct {
    /// A quarter of the block: the number of complex numbers.
    len: usize,
    /// Factors before the transform, for the even values of the spectrum and for the odd ones.
    even: Complex,
    odd: Complex,
    /// Factors of each step that halves the transforms, until they have 16 numbers.
    steps: Vec<Complex>,
    /// Factors to separate the two halves after the transform.
    split: Complex,
    /// Factors at the end.
    last: Complex,
}

impl Mdct {
    /// `block` is a power of two, at least 64.
    pub(crate) fn new(block: usize) -> Self {
        let len = block / 4;
        let n = block as f64;
        // The tables of `mdct_init`, with its expressions, as they are rounded.
        let trig = |i: usize| {
            let angle = PI / n * (4 * i) as f64;
            (angle.cos(), -angle.sin())
        };
        let step = |i: u32| Complex::collect(len >> (i + 1), |j| trig((2 * j) << i));
        Self {
            len,
            even: Complex::collect(len / 2, trig),
            odd: Complex::collect(len / 2, |i| trig(len - 1 - i)),
            steps: (0..len.ilog2() - 4).map(step).collect(),
            split: Complex::collect(len / 2, |i| {
                let angle = PI / n * (4 * i + 2) as f64;
                (angle.cos() * 0.5, -angle.sin() * 0.5)
            }),
            last: Complex::collect(len, |i| {
                let angle = PI / (2.0 * n) * (2 * i + 1) as f64;
                (angle.cos(), angle.sin())
            }),
        }
    }

    /// Computes the two different quarters of the block. The first half of the block is `first`, then the opposite of `first`
    /// backward. The second half is `second` backward, then `second`.
    ///
    /// `spectrum` has half the length of the block, `first` and `second` a quarter.
    pub(crate) fn inverse(&self, spectrum: &[f32], first: &mut [f32], second: &mut [f32], scratch: &mut Scratch) {
        let Scratch { from, to } = scratch;
        self.rotate(spectrum, from);

        let mut stride = 1;
        let mut steps = &self.steps[..];
        if let [step, next, rest @ ..] = steps {
            two_first_steps(step, next, from, to);
            std::mem::swap(from, to);
            stride = 4;
            steps = rest;
        }
        while let [step, next, rest @ ..] = steps {
            two_steps::<f32x4>(step, next, stride, from, to);
            std::mem::swap(from, to);
            stride *= 4;
            steps = rest;
        }
        if let [step] = steps {
            if stride == 1 {
                one_step::<f32>(step, stride, from, to);
            } else {
                one_step::<f32x4>(step, stride, from, to);
            }
            std::mem::swap(from, to);
            stride *= 2;
        }
        if stride < 4 {
            last_steps::<f32>(from, to);
        } else {
            last_steps::<f32x4>(from, to);
        }
        self.finish(to, first, second);
    }

    fn rotate(&self, spectrum: &[f32], out: &mut Complex) {
        let half = self.len / 2;
        let (first_re, last_re) = out.re.split_at_mut(half);
        let (first_im, last_im) = out.im.split_at_mut(half);
        let [first_re, last_re, first_im, last_im] = [first_re, last_re, first_im, last_im].map(as_vectors_mut);
        let [even_c, even_s, odd_c, odd_s] =
            [&self.even.re, &self.even.im, &self.odd.re, &self.odd.im].map(|x| as_vectors(x));
        let count = first_re.len();
        let (last_re, first_im, last_im) = (&mut last_re[..count], &mut first_im[..count], &mut last_im[..count]);
        let (even_c, even_s, odd_c, odd_s) = (&even_c[..count], &even_s[..count], &odd_c[..count], &odd_s[..count]);

        for (i, spectrum) in spectrum.chunks_exact(16).enumerate().take(count) {
            let values = as_vectors(spectrum);
            let values = [values[0], values[1], values[2], values[3]].map(f32x4::from);
            let [a, c, b, d] = f32x4::transpose(values);

            let (cos, sin) = (f32x4::from(even_c[i]), f32x4::from(even_s[i]));
            first_re[i] = (a * sin + b * cos).into();
            first_im[i] = (a * cos - b * sin).into();

            let (cos, sin) = (f32x4::from(odd_c[i]), f32x4::from(odd_s[i]));
            let minus_d = d ^ f32x4::splat(-0.0);
            last_re[count - 1 - i] = reverse(minus_d * sin - c * cos).into();
            last_im[count - 1 - i] = reverse(c * sin - d * cos).into();
        }
    }

    fn finish(&self, from: &Complex, first: &mut [f32], second: &mut [f32]) {
        let [re, im, split_c, split_s] = [&from.re, &from.im, &self.split.re, &self.split.im].map(|x| as_vectors(x));
        let [last_c, last_s] = [&self.last.re, &self.last.im].map(|x| as_vectors(x));
        let [first, second] = [first, second].map(as_vectors_mut);
        let count = re.len();
        let (im, last_c, last_s) = (&im[..count], &last_c[..count], &last_s[..count]);
        let (first, second) = (&mut first[..count], &mut second[..count]);
        let half = f32x4::splat(0.5);
        for (i, (cos, sin)) in split_c.iter().zip(split_s).enumerate() {
            let opposite = count - 1 - i;
            let (a_re, a_im) = (f32x4::from(re[i]), f32x4::from(im[i]));
            let (b_re, b_im) = (reverse(re[opposite].into()), reverse(im[opposite].into()));
            let (cos, sin) = (f32x4::from(*cos), f32x4::from(*sin));

            let r0 = a_im - b_im;
            let r1 = a_re + b_re;
            let r2 = r1 * cos + r0 * sin;
            let r3 = r1 * sin - r0 * cos;
            let r0 = (a_im + b_im) * half;
            let r1 = (a_re - b_re) * half;

            let (w_re, w_im) = (r0 + r2, r1 + r3);
            let (cos, sin) = (f32x4::from(last_c[i]), f32x4::from(last_s[i]));
            first[opposite] = reverse(w_re * sin - w_im * cos).into();
            second[i] = (-(w_re * cos + w_im * sin)).into();

            let (w_re, w_im) = (reverse(r0 - r2), reverse(r3 - r1));
            let (cos, sin) = (f32x4::from(last_c[opposite]), f32x4::from(last_s[opposite]));
            first[i] = reverse(w_re * sin - w_im * cos).into();
            second[opposite] = (-(w_re * cos + w_im * sin)).into();
        }
    }
}

/// One number, or a vector of four.
trait Lanes: Copy + Add<Output = Self> + Sub<Output = Self> + Mul<Output = Self> {
    type Group: Copy + bytemuck::Pod;

    fn load(group: Self::Group) -> Self;
    fn store(self) -> Self::Group;
    fn splat(value: f32) -> Self;
}

impl Lanes for f32 {
    type Group = f32;

    #[inline]
    fn load(group: f32) -> Self {
        group
    }

    #[inline]
    fn store(self) -> f32 {
        self
    }

    #[inline]
    fn splat(value: f32) -> Self {
        value
    }
}

impl Lanes for f32x4 {
    type Group = [f32; 4];

    #[inline]
    fn load(group: [f32; 4]) -> Self {
        group.into()
    }

    #[inline]
    fn store(self) -> [f32; 4] {
        self.into()
    }

    #[inline]
    fn splat(value: f32) -> Self {
        Self::splat(value)
    }
}

/// Splits into `N` parts of the same length.
#[inline]
fn split<const N: usize, T>(values: &[T]) -> [&[T]; N] {
    let len = values.len() / N;
    std::array::from_fn(|i| &values[i * len..][..len])
}

/// Splits into `N` parts of the same length.
#[inline]
fn split_mut<const N: usize, T>(values: &mut [T]) -> [&mut [T]; N] {
    let len = values.len() / N;
    let mut chunks = values.chunks_exact_mut(len);
    std::array::from_fn(|_| chunks.next().expect("enough parts"))
}

/// The difference `(re, im)` multiplied by a factor. Its imaginary part is the opposite of a sine.
#[inline]
fn turn<V: Lanes>(re: V, im: V, cos: V, sin: V) -> (V, V) {
    (im * sin + re * cos, im * cos - re * sin)
}

/// The first two steps, where the factors change with each number.
fn two_first_steps(step: &Complex, next: &Complex, from: &Complex, to: &mut Complex) {
    let [re0, re1, re2, re3] = split(as_vectors(&from.re));
    let [im0, im1, im2, im3] = split(as_vectors(&from.im));
    let [cos0, cos1] = split(as_vectors(&step.re));
    let [sin0, sin1] = split(as_vectors(&step.im));
    let (cos2, sin2) = (as_vectors(&next.re), as_vectors(&next.im));
    let count = re0.len();
    let (cos1, sin1, cos2, sin2) = (&cos1[..count], &sin1[..count], &cos2[..count], &sin2[..count]);
    let (cos0, sin0) = (&cos0[..count], &sin0[..count]);
    let (re1, re2, re3) = (&re1[..count], &re2[..count], &re3[..count]);
    let (im0, im1, im2, im3) = (&im0[..count], &im1[..count], &im2[..count], &im3[..count]);

    let out_re = as_vectors_mut(&mut to.re).chunks_exact_mut(4);
    let out_im = as_vectors_mut(&mut to.im).chunks_exact_mut(4);
    for (i, (out_re, out_im)) in out_re.zip(out_im).enumerate().take(count) {
        let load = f32x4::from;
        let (a_re, a_im) = (load(re0[i]), load(im0[i]));
        let (b_re, b_im) = (load(re1[i]), load(im1[i]));
        let (c_re, c_im) = (load(re2[i]), load(im2[i]));
        let (d_re, d_im) = (load(re3[i]), load(im3[i]));

        let (e_re, e_im) = (a_re + c_re, a_im + c_im);
        let (f_re, f_im) = (b_re + d_re, b_im + d_im);
        let (g_re, g_im) = turn(a_re - c_re, a_im - c_im, load(cos0[i]), load(sin0[i]));
        let (h_re, h_im) = turn(b_re - d_re, b_im - d_im, load(cos1[i]), load(sin1[i]));

        let (cos, sin) = (load(cos2[i]), load(sin2[i]));
        let (j_re, j_im) = turn(e_re - f_re, e_im - f_im, cos, sin);
        let (k_re, k_im) = turn(g_re - h_re, g_im - h_im, cos, sin);
        let re = f32x4::transpose([e_re + f_re, g_re + h_re, j_re, k_re]);
        let im = f32x4::transpose([e_im + f_im, g_im + h_im, j_im, k_im]);
        for (out, value) in out_re.iter_mut().zip(re) {
            *out = value.into();
        }
        for (out, value) in out_im.iter_mut().zip(im) {
            *out = value.into();
        }
    }
}

/// Two steps on groups of `stride` numbers with the same factors.
fn two_steps<V: Lanes>(step: &Complex, next: &Complex, stride: usize, from: &Complex, to: &mut Complex) {
    let [re0, re1, re2, re3] = split(&from.re);
    let [im0, im1, im2, im3] = split(&from.im);
    let out_re = to.re.chunks_exact_mut(4 * stride);
    let out_im = to.im.chunks_exact_mut(4 * stride);
    let quarter = next.re.len();
    for (i, (out_re, out_im)) in out_re.zip(out_im).enumerate() {
        let range = i * stride..(i + 1) * stride;
        let [re0, re1, re2, re3]: [&[V::Group]; 4] =
            [re0, re1, re2, re3].map(|part| bytemuck::cast_slice(&part[range.clone()]));
        let [im0, im1, im2, im3]: [&[V::Group]; 4] =
            [im0, im1, im2, im3].map(|part| bytemuck::cast_slice(&part[range.clone()]));
        let [out_re0, out_re1, out_re2, out_re3] = split_mut::<4, V::Group>(bytemuck::cast_slice_mut(out_re));
        let [out_im0, out_im1, out_im2, out_im3] = split_mut::<4, V::Group>(bytemuck::cast_slice_mut(out_im));
        let [cos0, sin0] = [step.re[i], step.im[i]].map(V::splat);
        let [cos1, sin1] = [step.re[i + quarter], step.im[i + quarter]].map(V::splat);
        let [cos2, sin2] = [next.re[i], next.im[i]].map(V::splat);
        let count = re0.len();
        for j in 0..count {
            let (a_re, a_im) = (V::load(re0[j]), V::load(im0[j]));
            let (b_re, b_im) = (V::load(re1[j]), V::load(im1[j]));
            let (c_re, c_im) = (V::load(re2[j]), V::load(im2[j]));
            let (d_re, d_im) = (V::load(re3[j]), V::load(im3[j]));

            let (e_re, e_im) = (a_re + c_re, a_im + c_im);
            let (f_re, f_im) = (b_re + d_re, b_im + d_im);
            let (g_re, g_im) = turn(a_re - c_re, a_im - c_im, cos0, sin0);
            let (h_re, h_im) = turn(b_re - d_re, b_im - d_im, cos1, sin1);

            let (j_re, j_im) = turn(e_re - f_re, e_im - f_im, cos2, sin2);
            let (k_re, k_im) = turn(g_re - h_re, g_im - h_im, cos2, sin2);
            out_re0[j] = (e_re + f_re).store();
            out_im0[j] = (e_im + f_im).store();
            out_re1[j] = (g_re + h_re).store();
            out_im1[j] = (g_im + h_im).store();
            out_re2[j] = j_re.store();
            out_im2[j] = j_im.store();
            out_re3[j] = k_re.store();
            out_im3[j] = k_im.store();
        }
    }
}

/// One step on groups of `stride` numbers with the same factor.
fn one_step<V: Lanes>(step: &Complex, stride: usize, from: &Complex, to: &mut Complex) {
    let [re0, re1] = split(&from.re);
    let [im0, im1] = split(&from.im);
    let out_re = to.re.chunks_exact_mut(2 * stride);
    let out_im = to.im.chunks_exact_mut(2 * stride);
    for (i, (out_re, out_im)) in out_re.zip(out_im).enumerate() {
        let range = i * stride..(i + 1) * stride;
        let [re0, re1]: [&[V::Group]; 2] = [re0, re1].map(|part| bytemuck::cast_slice(&part[range.clone()]));
        let [im0, im1]: [&[V::Group]; 2] = [im0, im1].map(|part| bytemuck::cast_slice(&part[range.clone()]));
        let [out_re0, out_re1] = split_mut::<2, V::Group>(bytemuck::cast_slice_mut(out_re));
        let [out_im0, out_im1] = split_mut::<2, V::Group>(bytemuck::cast_slice_mut(out_im));
        let [cos, sin] = [step.re[i], step.im[i]].map(V::splat);
        for j in 0..re0.len() {
            let (a_re, a_im) = (V::load(re0[j]), V::load(im0[j]));
            let (b_re, b_im) = (V::load(re1[j]), V::load(im1[j]));
            let (c_re, c_im) = turn(a_re - b_re, a_im - b_im, cos, sin);
            out_re0[j] = (a_re + b_re).store();
            out_im0[j] = (a_im + b_im).store();
            out_re1[j] = c_re.store();
            out_im1[j] = c_im.store();
        }
    }
}

/// The last four steps, on groups of 16 numbers, with factors that are known.
fn last_steps<V: Lanes>(from: &Complex, to: &mut Complex) {
    let re: [&[V::Group]; 16] = split(&from.re).map(bytemuck::cast_slice);
    let im: [&[V::Group]; 16] = split(&from.im).map(bytemuck::cast_slice);
    let out_re: [&mut [V::Group]; 16] = split_mut(&mut to.re).map(bytemuck::cast_slice_mut);
    let out_im: [&mut [V::Group]; 16] = split_mut(&mut to.im).map(bytemuck::cast_slice_mut);
    let count = re[0].len();
    let re = re.map(|part| &part[..count]);
    let im = im.map(|part| &part[..count]);
    for i in 0..count {
        // The numbers are in the opposite order in libvorbis.
        let mut x_re: [V; 16] = std::array::from_fn(|j| V::load(re[15 - j][i]));
        let mut x_im: [V; 16] = std::array::from_fn(|j| V::load(im[15 - j][i]));
        butterfly_32(&mut x_re, &mut x_im);
        for j in 0..16u8 {
            let at = usize::from((15 - j).reverse_bits() >> 4);
            out_re[at][i] = x_re[usize::from(j)].store();
            out_im[at][i] = x_im[usize::from(j)].store();
        }
    }
}

const COS_PI_8: f32 = 0.923_879_5;
const COS_2_PI_8: f32 = std::f32::consts::FRAC_1_SQRT_2;
const COS_3_PI_8: f32 = 0.382_683_43;

/// The numbers `x[2 * i]` and `x[2 * i + 1]` of `mdct_butterfly_32` in libvorbis are `re[i]` and `im[i]`.
#[inline]
fn butterfly_32<V: Lanes>(re: &mut [V; 16], im: &mut [V; 16]) {
    let [c1, c2, c3] = [COS_PI_8, COS_2_PI_8, COS_3_PI_8].map(V::splat);
    let difference = |x: &[V; 16], i: usize| x[i + 8] - x[i];
    let opposite = |x: &[V; 16], i: usize| x[i] - x[i + 8];
    // The new values of the first half. The order of each subtraction is that of libvorbis.
    let (r0, r1) = (opposite(re, 0), opposite(im, 0));
    let x0 = (r1 * c3 + r0 * c1, r1 * c1 - r0 * c3);
    let (r0, r1) = (opposite(re, 1), opposite(im, 1));
    let x1 = ((r1 + r0) * c2, (r1 - r0) * c2);
    let (r0, r1) = (opposite(re, 2), opposite(im, 2));
    let x2 = (r1 * c1 + r0 * c3, r1 * c3 - r0 * c1);
    let x3 = (opposite(im, 3), difference(re, 3));
    let (r0, r1) = (difference(re, 4), difference(im, 4));
    let x4 = (r0 * c3 - r1 * c1, r1 * c3 + r0 * c1);
    let (r0, r1) = (difference(re, 5), difference(im, 5));
    let x5 = ((r0 - r1) * c2, (r0 + r1) * c2);
    let (r0, r1) = (difference(re, 6), difference(im, 6));
    let x6 = (r0 * c1 - r1 * c3, r0 * c3 + r1 * c1);
    let x7 = (difference(re, 7), difference(im, 7));
    for (i, (new_re, new_im)) in [x0, x1, x2, x3, x4, x5, x6, x7].into_iter().enumerate() {
        re[i + 8] = re[i + 8] + re[i];
        im[i + 8] = im[i + 8] + im[i];
        (re[i], im[i]) = (new_re, new_im);
    }
    butterfly_16::<V, 0>(re, im);
    butterfly_16::<V, 8>(re, im);
}

/// `mdct_butterfly_16` of libvorbis, on the numbers from `AT`.
#[inline]
fn butterfly_16<V: Lanes, const AT: usize>(re: &mut [V; 16], im: &mut [V; 16]) {
    let c2 = V::splat(COS_2_PI_8);
    let (r0, r1) = (im[AT] - im[AT + 4], re[AT] - re[AT + 4]);
    let x0 = ((r0 + r1) * c2, (r0 - r1) * c2);
    let x1 = (im[AT + 1] - im[AT + 5], re[AT + 5] - re[AT + 1]);
    let (r0, r1) = (re[AT + 6] - re[AT + 2], im[AT + 6] - im[AT + 2]);
    let x2 = ((r0 - r1) * c2, (r0 + r1) * c2);
    let x3 = (re[AT + 7] - re[AT + 3], im[AT + 7] - im[AT + 3]);
    for (i, (new_re, new_im)) in [x0, x1, x2, x3].into_iter().enumerate() {
        re[AT + i + 4] = re[AT + i + 4] + re[AT + i];
        im[AT + i + 4] = im[AT + i + 4] + im[AT + i];
        (re[AT + i], im[AT + i]) = (new_re, new_im);
    }
    for at in [AT, AT + 4] {
        butterfly_8(re, im, at);
    }
}

/// `mdct_butterfly_8` of libvorbis, on the numbers from `at`.
#[inline]
fn butterfly_8<V: Lanes>(re: &mut [V; 16], im: &mut [V; 16], at: usize) {
    let [re0, re1, re2, re3] = [0, 1, 2, 3].map(|i| re[at + i]);
    let [im0, im1, im2, im3] = [0, 1, 2, 3].map(|i| im[at + i]);
    let (r0, r1, r2, r3) = (re3 + re1, re3 - re1, re2 + re0, re2 - re0);
    re[at + 3] = r0 + r2;
    re[at + 2] = r0 - r2;
    let (r0, r2) = (im2 - im0, im3 - im1);
    re[at] = r1 + r0;
    re[at + 1] = r1 - r0;
    im[at + 1] = r2 + r3;
    im[at] = r2 - r3;
    let (r0, r1) = (im2 + im0, im3 + im1);
    im[at + 3] = r1 + r0;
    im[at + 2] = r1 - r0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_is_the_sum_of_cosines() {
        for block in [64, 128, 256, 512, 1024, 2048, 4096, 8192] {
            let half = block / 2;
            // Few values, because the sum below is slow.
            let spectrum: Vec<f32> = (0..half)
                .map(|i| {
                    if i % 97 == 3 || i < 5 || i + 2 > half {
                        ((i * 7919) % 201) as f32 / 100.0 - 1.0
                    } else {
                        0.0
                    }
                })
                .collect();
            let (mut first, mut second) = (vec![0.0; block / 4], vec![0.0; block / 4]);
            Mdct::new(block).inverse(&spectrum, &mut first, &mut second, &mut Scratch::new(block));

            let expected = |n: usize| {
                let angle =
                    |k: usize| PI / (2 * block) as f64 * ((2 * n + 1 + half) * (2 * k + 1) % (4 * block)) as f64;
                let terms = spectrum.iter().enumerate().filter(|(_, &value)| value != 0.0);
                terms.map(|(k, &value)| f64::from(value) * angle(k).cos()).sum::<f64>()
            };
            let quarter = block / 4;
            for i in (0..quarter).step_by(1 + quarter / 50) {
                for (n, value) in [
                    (i, first[i]),
                    (half - 1 - i, -first[i]),
                    (half + quarter + i, second[i]),
                    (half + quarter - 1 - i, second[i]),
                ] {
                    let expected = expected(n);
                    assert!(
                        (f64::from(value) - expected).abs() < 1e-3,
                        "{block}: {n} is {value}, not {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn constants_are_cosines() {
        assert_eq!(COS_PI_8, (PI / 8.0).cos() as f32);
        assert_eq!(COS_3_PI_8, (3.0 * PI / 8.0).cos() as f32);
    }
}
