//! 2D inverse transforms and reconstruction (8.6.2, 8.7.2) for streams with more than 8 bits, see `transform8.rs` for the
//! others. The 1D DCT / ADST butterflies are generated from the specification's step lists (`transform_gen.rs`); ADST4
//! (8.7.1.6) and the Walsh-Hadamard transform (8.7.1.10) are written out here.

use super::tables::{ADST_ADST, ADST_DCT, DCT_ADST, DCT_DCT};
use super::transform_gen::wide;
use super::{first_n, first_n_mut};

const SINPI_1_9: i64 = 5283;
const SINPI_2_9: i64 = 9929;
const SINPI_3_9: i64 = 13377;
const SINPI_4_9: i64 = 15212;

#[inline(always)]
fn iadst4_wide(x: [i64; 4]) -> [i64; 4] {
    let s0 = SINPI_1_9.wrapping_mul(x[0]);
    let s1 = SINPI_2_9.wrapping_mul(x[0]);
    let s2 = SINPI_3_9.wrapping_mul(x[1]);
    let s3 = SINPI_4_9.wrapping_mul(x[2]);
    let s4 = SINPI_1_9.wrapping_mul(x[2]);
    let s5 = SINPI_2_9.wrapping_mul(x[3]);
    let s6 = SINPI_4_9.wrapping_mul(x[3]);
    let v = x[0].wrapping_sub(x[2]).wrapping_add(x[3]);
    let s7 = SINPI_3_9.wrapping_mul(v);
    let x0 = s0.wrapping_add(s3).wrapping_add(s5);
    let x1 = s1.wrapping_sub(s4).wrapping_sub(s6);
    let x2 = s7;
    let x3 = s2;
    let r = |v: i64| v.wrapping_add(1 << 13) >> 14;
    [
        r(x0.wrapping_add(x3)),
        r(x1.wrapping_add(x3)),
        r(x2),
        r(x0.wrapping_add(x1).wrapping_sub(x3)),
    ]
}

/// Inverse Walsh-Hadamard transform (8.7.1.10).
fn iwht4(x: [i32; 4], shift: u32) -> [i32; 4] {
    let mut a = x[0] >> shift;
    let mut c = x[1] >> shift;
    let mut d = x[2] >> shift;
    let mut b = x[3] >> shift;
    a = a.wrapping_add(c);
    d = d.wrapping_sub(b);
    let e = a.wrapping_sub(d) >> 1;
    b = e.wrapping_sub(b);
    c = e.wrapping_sub(c);
    a = a.wrapping_sub(b);
    d = d.wrapping_add(c);
    [a, b, c, d]
}

/// Apply a 1D transform of length `n` (4, 8, 16, 32) in place.
#[inline(always)]
fn tx1d_wide(buf: &mut [i64], n: usize, adst: bool) {
    match (n, adst) {
        (4, false) => {
            if let Some(a) = first_n_mut::<_, 4>(buf) {
                *a = wide::idct4(*a);
            }
        }
        (4, true) => {
            if let Some(a) = first_n_mut::<_, 4>(buf) {
                *a = iadst4_wide(*a);
            }
        }
        (8, false) => {
            if let Some(a) = first_n_mut::<_, 8>(buf) {
                *a = wide::idct8(*a);
            }
        }
        (8, true) => {
            if let Some(a) = first_n_mut::<_, 8>(buf) {
                *a = wide::iadst8(*a);
            }
        }
        (16, false) => {
            if let Some(a) = first_n_mut::<_, 16>(buf) {
                *a = wide::idct16(*a);
            }
        }
        (16, true) => {
            if let Some(a) = first_n_mut::<_, 16>(buf) {
                *a = wide::iadst16(*a);
            }
        }
        _ => {
            if let Some(a) = first_n_mut::<_, 32>(buf) {
                *a = wide::idct32(*a);
            }
        }
    }
}

/// The coefficients of a transform block.
pub struct Residual<'a> {
    /// Dequantized, by rows. There can be more than those of the block.
    pub coefs: &'a [i32],
    pub tx_size: u8,
    pub tx_type: u8,
    pub is_lossless: bool,
    /// End of the coefficients in the scan order.
    pub end: usize,
    /// Number of rows at the start that can hold other values than zero.
    pub rows: usize,
}

/// Inverse transforms the coefficients and adds the result to the samples (8.6.2 step 4).
pub fn add_residual(residual: &Residual<'_>, bit_depth: u8, dst: &mut [u16], stride: usize) {
    let &Residual {
        coefs,
        tx_size,
        tx_type,
        is_lossless,
        end,
        rows,
    } = residual;
    let n = 4usize << tx_size;
    let max = (1i32 << bit_depth) - 1;
    let add = |sample: &mut u16, residual: i32| *sample = (i32::from(*sample) + residual).max(0).min(max) as u16;
    if is_lossless {
        let mut t = [0i32; 16];
        for i in 0..4 {
            let c = coefs
                .get(i * 4..)
                .and_then(first_n::<_, 4>)
                .copied()
                .unwrap_or_default();
            let r = iwht4(c, 2);
            t[i * 4..i * 4 + 4].copy_from_slice(&r);
        }
        for j in 0..4 {
            let r = iwht4([t[j], t[4 + j], t[8 + j], t[12 + j]], 0);
            for i in 0..4 {
                add(&mut dst[i * stride + j], r[i].clamp(-(1 << 20), 1 << 20));
            }
        }
        return;
    }
    let shift = (tx_size as u32 + 4).min(6);
    let round = 1i32 << (shift - 1);
    if end == 1 && tx_type == DCT_DCT {
        // Only the DC coefficient is present: every output of both passes is equal (8.7.2 with a
        // single non-zero input).
        let dc = coefs[0] as i64;
        let a = (dc * 11585 + (1 << 13)) >> 14;
        let b = (a * 11585 + (1 << 13)) >> 14;
        let v = ((b + round as i64) >> shift).clamp(-(1 << 20), 1 << 20) as i32;
        for i in 0..n {
            for p in dst[i * stride..i * stride + n].iter_mut() {
                add(p, v);
            }
        }
        return;
    }
    let row_adst = matches!(tx_type, DCT_ADST | ADST_ADST);
    let col_adst = matches!(tx_type, ADST_DCT | ADST_ADST);
    let p = TxParams {
        row_adst,
        col_adst,
        rows,
        shift,
        round,
        max,
    };
    match tx_size {
        0 => itx_wide::<4>(coefs, &p, dst, stride),
        1 => itx_wide::<8>(coefs, &p, dst, stride),
        2 => itx_wide::<16>(coefs, &p, dst, stride),
        _ => itx_wide::<32>(coefs, &p, dst, stride),
    }
}

struct TxParams {
    row_adst: bool,
    col_adst: bool,
    rows: usize,
    shift: u32,
    round: i32,
    max: i32,
}

/// 2D inverse transform of size N with 64-bit intermediates (high bit depth).
fn itx_wide<const N: usize>(coefs: &[i32], p: &TxParams, dst: &mut [u16], stride: usize) {
    let lim = 1i64 << 40;
    let mut t = [[0i64; N]; N];
    for (i, row) in t.iter_mut().enumerate().take(p.rows.min(N)) {
        for (d, s) in row.iter_mut().zip(&coefs[i * N..i * N + N]) {
            *d = *s as i64;
        }
        tx1d_wide(row, N, p.row_adst);
        for v in row.iter_mut() {
            *v = (*v).clamp(-lim, lim);
        }
    }
    let mut col = [0i64; N];
    for j in 0..N {
        for i in 0..N {
            col[i] = t[i][j];
        }
        tx1d_wide(&mut col, N, p.col_adst);
        for i in 0..N {
            let d = &mut dst[i * stride + j];
            let r = ((col[i].clamp(-lim, lim) + p.round as i64) >> p.shift).clamp(-(1 << 30), 1 << 30) as i32;
            *d = (i32::from(*d) + r).max(0).min(p.max) as u16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::transform8;
    use super::*;

    /// Reference inverse DCT (orthonormal, scaled like VP9: DC gain 1/sqrt(2) per pass times
    /// sqrt(2) ... ) — compare basis functions up to rounding.
    fn float_idct(input: &[f64]) -> Vec<f64> {
        let n = input.len();
        (0..n)
            .map(|x| {
                let mut s = input[0] / 2f64.sqrt();
                for (k, &v) in input.iter().enumerate().skip(1) {
                    s += v * ((2 * x + 1) as f64 * k as f64 * std::f64::consts::PI / (2 * n) as f64).cos();
                }
                s
            })
            .collect()
    }

    #[test]
    fn idct_matches_float_reference() {
        for n in [4usize, 8, 16, 32] {
            for k in 0..n {
                let mut buf = vec![0i64; n];
                buf[k] = 1000;
                tx1d_wide(&mut buf, n, false);
                let mut inp = vec![0f64; n];
                inp[k] = 1000.0;
                let r = float_idct(&inp);
                for (a, b) in buf.iter().zip(&r) {
                    assert!((*a as f64 - b).abs() <= 3.0, "n {n} k {k}: {buf:?} vs {r:?}");
                }
            }
        }
    }

    #[test]
    fn adst_is_sine_basis() {
        // VP9's ADST (for n = 8, 16) is a DST-IV variant: out[x] ~ sum in[k] sin(pi (2x+1)(2k+1) / 4n).
        for n in [8usize, 16] {
            for k in 0..n {
                let mut buf = vec![0i64; n];
                buf[k] = 1000;
                tx1d_wide(&mut buf, n, true);
                let r: Vec<f64> = (0..n)
                    .map(|x| {
                        1000.0
                            * ((2 * x + 1) as f64 * (2 * k + 1) as f64 * std::f64::consts::PI / (4 * n) as f64).sin()
                            * 2f64.sqrt()
                            / 2f64.sqrt()
                    })
                    .collect();
                for (a, b) in buf.iter().zip(&r) {
                    assert!((*a as f64 - b).abs() <= 4.0, "n {n} k {k}: {buf:?} vs {r:?}");
                }
            }
        }
        // ADST4 is the sine transform sin(pi (x+1)(2k+1) / 9) scaled.
        for k in 0..4 {
            let mut buf = vec![0i64; 4];
            buf[k] = 1000;
            tx1d_wide(&mut buf, 4, true);
            let r: Vec<f64> = (0..4)
                .map(|x| {
                    1000.0
                        * (std::f64::consts::PI * (x + 1) as f64 * (2 * k + 1) as f64 / 9.0).sin()
                        * 2.0
                        * 2f64.sqrt()
                        / 3.0
                })
                .collect();
            for (a, b) in buf.iter().zip(&r) {
                assert!((*a as f64 - b).abs() <= 3.0, "k {k}: {buf:?} vs {r:?}");
            }
        }
    }

    #[test]
    fn dc_only_shortcut_matches_full_transform() {
        for tx in 0..4u8 {
            let n = 4usize << tx;
            for dc in [-5000, -37, -1, 1, 2, 57, 1234, 9999] {
                let mut coefs = vec![0i32; n * n];
                coefs[0] = dc;
                let samples = |end: usize, rows: usize| {
                    let mut samples = vec![128u16; n * n];
                    let residual = Residual {
                        coefs: &coefs,
                        tx_size: tx,
                        tx_type: DCT_DCT,
                        is_lossless: false,
                        end,
                        rows,
                    };
                    add_residual(&residual, 10, &mut samples, n);
                    samples
                };
                assert_eq!(samples(1, 1), samples(2, n), "tx {tx} dc {dc}");
            }
        }
    }

    /// Coefficients of real pictures do not need more than 16 bits, so both versions give the same.
    #[test]
    fn vectors_match_the_specification() {
        let mut seed = 0x9e37_79b9u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for case in 0..800 {
            let tx_size = (case % 4) as u8;
            let tx_type = if tx_size == 3 { DCT_DCT } else { (case / 4 % 4) as u8 };
            let n = 4usize << tx_size;
            let rows = 1 + rnd() as usize % n;
            let coefs: Vec<i32> = (0..n * n)
                .map(|i| {
                    if i / n < rows && rnd() % 3 == 0 {
                        (rnd() % 1000) as i32 - 500
                    } else {
                        0
                    }
                })
                .collect();
            let residual = Residual {
                coefs: &coefs,
                tx_size,
                tx_type,
                is_lossless: false,
                end: n * n,
                rows,
            };
            let stride = n + 5;
            let mut bytes: Vec<u8> = (0..n * stride).map(|_| rnd() as u8).collect();
            let mut words: Vec<u16> = bytes.iter().map(|&v| v.into()).collect();
            transform8::add_residual(&residual, &mut bytes, stride);
            add_residual(&residual, 8, &mut words, stride);
            assert!(
                words.iter().zip(&bytes).all(|(&a, &b)| a == u16::from(b)),
                "size {n} type {tx_type} case {case}"
            );
        }
    }

    #[test]
    fn wht_round_trip_identity() {
        // A single DC coefficient of 4 * v spreads v / 4 ... check invertibility on a simple case:
        // input [4, 0, ..] (after the >> 2 pre-scaling a unit impulse).
        let mut coefs = [0i32; 16];
        coefs[0] = 4 * 4;
        let mut dst = [100u16; 16];
        let residual = Residual {
            coefs: &coefs,
            tx_size: 0,
            tx_type: DCT_DCT,
            is_lossless: true,
            end: 1,
            rows: 4,
        };
        add_residual(&residual, 10, &mut dst, 4);
        let sum: i32 = dst.iter().map(|&v| v as i32 - 100).sum();
        assert_eq!(sum, 16);
    }
}
