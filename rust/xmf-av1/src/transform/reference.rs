//! The text of the specification as directly as possible, to check the vectors against it.

use super::{add_inverse_transform, InverseTransform};
use crate::types::{Tx1d, TxSize, TxType};

const COS: [i64; 65] = [
    4096, 4095, 4091, 4085, 4076, 4065, 4052, 4036, 4017, 3996, 3973, 3948, 3920, 3889, 3857, 3822, 3784, 3745, 3703,
    3659, 3612, 3564, 3513, 3461, 3406, 3349, 3290, 3229, 3166, 3102, 3035, 2967, 2896, 2824, 2751, 2675, 2598, 2520,
    2440, 2359, 2276, 2191, 2106, 2019, 1931, 1842, 1751, 1660, 1567, 1474, 1380, 1285, 1189, 1092, 995, 897, 799, 700,
    601, 501, 401, 301, 201, 101, 0,
];

fn cos128(angle: i64) -> i64 {
    let angle = (angle & 255) as usize;
    match angle {
        0..=64 => COS[angle],
        65..=128 => -COS[128 - angle],
        129..=192 => -COS[angle - 128],
        _ => COS[256 - angle],
    }
}

fn round2(value: i64, bits: u32) -> i64 {
    if bits == 0 {
        value
    } else {
        (value + (1 << (bits - 1))) >> bits
    }
}

/// The cosine transform by its definition, with recursion on the even values. It only differs by the rounding.
fn exact(kind: Tx1d, input: &[f64]) -> Vec<f64> {
    use std::f64::consts::PI;
    let count = input.len() as f64;
    let mut out: Vec<f64> = (0..input.len())
        .map(|n| {
            let n = n as f64;
            let terms = input.iter().enumerate().map(|(k, x)| {
                let k = k as f64;
                match kind {
                    Tx1d::Dct if k == 0.0 => x * 0.5f64.sqrt(),
                    Tx1d::Dct => x * ((2.0 * n + 1.0) * k * PI / (2.0 * count)).cos(),
                    Tx1d::Identity => 0.0,
                    _ if input.len() == 4 => x * ((n + 1.0) * (2.0 * k + 1.0) * PI / 9.0).sin() * 8.0f64.sqrt() / 3.0,
                    _ => x * ((2.0 * n + 1.0) * (2.0 * k + 1.0) * PI / (4.0 * count)).sin(),
                }
            });
            terms.sum()
        })
        .collect();
    if kind == Tx1d::Identity {
        out = input.iter().map(|x| x * (count / 2.0).sqrt()).collect();
    }
    if kind == Tx1d::FlipAdst {
        out.reverse();
    }
    out
}

fn numbers() -> impl Iterator<Item = u32> {
    std::iter::successors(Some(0x1234_5678u32), |x| {
        let x = x ^ (x << 13);
        let x = x ^ (x >> 17);
        Some(x ^ (x << 5))
    })
}

fn is_allowed(size: TxSize, kind: TxType) -> bool {
    let (vertical, horizontal) = kind.parts();
    let is_allowed = |side: usize, kind: Tx1d| match kind {
        Tx1d::Dct => true,
        Tx1d::Identity => side <= 32,
        _ => side <= 16,
    };
    is_allowed(size.height(), vertical) && is_allowed(size.width(), horizontal)
}

/// Compares all the transforms with their mathematical definition.
#[test]
fn transforms_are_close_to_their_definition() {
    let mut numbers = numbers();
    for (&size, &kind) in TxSize::ALL
        .iter()
        .flat_map(|size| TxType::ALL.iter().map(move |kind| (size, kind)))
    {
        if !is_allowed(size, kind) {
            continue;
        }
        let (width, height) = (size.width(), size.height());
        let coded = [1 << size.coded_width_log2(), 1 << size.coded_height_log2()];
        for step in 0..20 {
            let mut coefs = vec![0; coded[0] * coded[1]];
            for coef in &mut coefs {
                let number = numbers.next().unwrap();
                if number % 8 < step {
                    *coef = (number >> 8) as i32 % 201 - 100;
                }
            }
            coefs[0] = (numbers.next().unwrap() % 4001) as i32 - 2000;

            // Rows first, as in the specification.
            let (vertical, horizontal) = kind.parts();
            let mut rows: Vec<Vec<f64>> = (0..height)
                .map(|row| {
                    let coef = |column: usize| {
                        let is_coded = row < coded[1] && column < coded[0];
                        f64::from(if is_coded { coefs[column * coded[1] + row] } else { 0 })
                    };
                    exact(horizontal, &(0..width).map(coef).collect::<Vec<_>>())
                })
                .collect();
            for column in 0..width {
                let values: Vec<f64> = rows.iter().map(|row| row[column]).collect();
                for (row, value) in rows.iter_mut().zip(exact(vertical, &values)) {
                    row[column] = value;
                }
            }
            let is_two_to_one = width == 2 * height || height == 2 * width;
            let scale = if is_two_to_one { 0.5f64.sqrt() } else { 1.0 };
            let scale = scale / f64::from(16 << super::row_shift(size));

            let transform = InverseTransform {
                coefs: &coefs,
                size,
                kind,
                is_lossless: false,
                rows: coded[1],
            };
            let stride = width + 3;
            let mut wide = vec![2000u16; stride * height];
            add_inverse_transform::<wide::i32x8, _>(&transform, 12, &mut wide, stride);
            let mut narrow = vec![2000u16; stride * height];
            add_inverse_transform::<wide::i16x8, _>(&transform, 12, &mut narrow, stride);
            assert_eq!(wide, narrow, "{size:?} {kind:?}");
            for (row, column) in (0..height).flat_map(|row| (0..width).map(move |column| (row, column))) {
                let expected = (2000.0 + rows[row][column] * scale).clamp(0.0, 4095.0);
                let actual = f64::from(wide[row * stride + column]);
                assert!(
                    (expected - actual).abs() < 2.0,
                    "{size:?} {kind:?} {row} {column}: {expected} {actual}"
                );
            }
            assert!(wide.chunks(stride).all(|row| row[width..] == [2000; 3]));
        }
    }
}

/// Runs the steps of the specification for the cosine transform, which are written for any length.
#[test]
fn cosine_transform_has_the_steps_of_the_specification() {
    fn brev(count: u32, value: usize) -> usize {
        (0..count).map(|bit| (value >> bit & 1) << (count - 1 - bit)).sum()
    }
    fn b(t: &mut [i64], a: usize, b: usize, angle: usize, is_flipped: bool) {
        let angle = angle as i64;
        let x = t[a] * cos128(angle) - t[b] * cos128(angle - 64);
        let y = t[a] * cos128(angle - 64) + t[b] * cos128(angle);
        (t[a], t[b]) = (round2(x, 12), round2(y, 12));
        if is_flipped {
            t.swap(a, b);
        }
    }
    fn h(t: &mut [i64], a: usize, b: usize) {
        (t[a], t[b]) = (t[a] + t[b], t[a] - t[b]);
    }

    // The transform with 8 values, step by step.
    let mut numbers = numbers();
    for _ in 0..100 {
        let input: [i64; 8] = std::array::from_fn(|_| i64::from(numbers.next().unwrap() % 4001) - 2000);
        let mut t: Vec<i64> = (0..8).map(|i| input[brev(3, i)]).collect();
        (0..2).for_each(|i| b(&mut t, 4 + i, 7 - i, 56 - 32 * i, false));
        (0..2).for_each(|i| b(&mut t, 2 * i, 2 * i + 1, 32 + 16 * i, i == 0));
        h(&mut t, 4, 5);
        h(&mut t, 7, 6);
        (0..2).for_each(|i| h(&mut t, i, 3 - i));
        b(&mut t, 6, 5, 32, true);
        (0..4).for_each(|i| h(&mut t, i, 7 - i));

        let lines = input.map(|value| wide::i32x8::splat(value as i32));
        let out = super::one_dimension::dct(&lines, super::Range::new(20));
        assert_eq!(out.map(|line| i64::from(line.to_array()[0])).as_slice(), t);
    }
}
