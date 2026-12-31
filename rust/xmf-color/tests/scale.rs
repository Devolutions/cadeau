//! Compares the scaling with exact sums.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]

use xmf_color::{scale_bgra, ConvertError, Plane, PlaneMut, Size};

fn size(width: usize, height: usize) -> Size {
    Size { width, height }
}

/// Simple generator of numbers, always the same.
struct Random(u32);

impl Random {
    fn next(&mut self) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) as usize
    }

    fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }
}

fn scale(pixels: &[u8], from: Size, to: Size) -> Vec<u8> {
    let src = Plane {
        data: pixels,
        stride: from.width * 4,
    };
    let mut out = vec![1; to.width * to.height * 4];
    let mut dst = PlaneMut {
        data: &mut out,
        stride: to.width * 4,
    };
    scale_bgra(src, from, &mut dst, to).unwrap();
    out
}

/// Length that two ranges have in common.
fn overlap(a: (u64, u64), b: (u64, u64)) -> u64 {
    a.1.min(b.1).saturating_sub(a.0.max(b.0))
}

/// Mean of the area of a pixel, as a fraction.
fn exact(pixels: &[u8], from: Size, to: Size, (x, y): (usize, usize), channel: usize) -> f64 {
    let [from_w, from_h, to_w, to_h, x, y] = [from.width, from.height, to.width, to.height, x, y].map(|v| v as u64);
    let mut sum = 0;
    for line in 0..from_h {
        let height = overlap((line * to_h, (line + 1) * to_h), (y * from_h, (y + 1) * from_h));
        for column in 0..from_w {
            let width = overlap((column * to_w, (column + 1) * to_w), (x * from_w, (x + 1) * from_w));
            let index = usize::try_from(line * from_w + column).unwrap() * 4 + channel;
            sum += height * width * u64::from(pixels[index]);
        }
    }
    sum as f64 / (from_w * from_h) as f64
}

#[test]
fn pixels_are_the_mean_of_their_area() {
    let mut random = Random(1);
    for _ in 0..150 {
        let from = size(1 + random.next() % 40, 1 + random.next() % 40);
        let to = size(
            1 + random.next() % (from.width + 3),
            1 + random.next() % (from.height + 3),
        );
        let pixels: Vec<u8> = (0..from.width * from.height * 4).map(|_| random.byte()).collect();
        let out = scale(&pixels, from, to);
        for (index, pixel) in out.chunks_exact(4).enumerate() {
            let position = (index % to.width, index / to.width);
            for (channel, value) in pixel.iter().enumerate().take(3) {
                let mean = exact(&pixels, from, to, position, channel);
                let error = (f64::from(*value) - mean).abs();
                assert!(error < 0.501, "{from:?} to {to:?} at {position:?}: {value} for {mean}");
            }
            assert_eq!(pixel[3], 255);
        }
    }
}

#[test]
fn plain_colors_do_not_change() {
    for value in [0, 1, 127, 254, 255] {
        for (from, to) in [
            (size(1920, 7), size(319, 3)),
            (size(3, 9000), size(1, 1)),
            (size(7, 5), size(7, 5)),
        ] {
            let out = scale(&vec![value; from.width * from.height * 4], from, to);
            assert!(out.chunks_exact(4).all(|pixel| pixel == [value, value, value, 255]));
        }
    }
}

#[test]
fn same_size_gives_the_same_pixels() {
    let mut random = Random(2);
    let from = size(33, 21);
    let mut pixels: Vec<u8> = (0..33 * 21 * 4).map(|_| random.byte()).collect();
    let out = scale(&pixels, from, from);
    pixels.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);
    assert_eq!(out, pixels);
}

#[test]
fn bytes_between_the_rows_are_left_alone() {
    let pixels = [[10; 8], [30; 8]].concat();
    let src = Plane {
        data: &[&pixels[..8], &[200; 5], &pixels[8..]].concat(),
        stride: 13,
    };
    let mut out = [7; 9 + 4];
    let mut dst = PlaneMut {
        data: &mut out,
        stride: 9,
    };
    scale_bgra(src, size(2, 2), &mut dst, size(1, 2)).unwrap();
    assert_eq!(out, [10, 10, 10, 255, 7, 7, 7, 7, 7, 30, 30, 30, 255]);
}

#[test]
fn impossible_sizes_are_refused() {
    let pixels = [9; 16];
    let run = |stride: usize, from: Size, out_len: usize, to: Size| {
        let mut out = vec![3; out_len];
        let src = Plane { data: &pixels, stride };
        let mut dst = PlaneMut {
            data: &mut out,
            stride: to.width.saturating_mul(4),
        };
        let result = scale_bgra(src, from, &mut dst, to);
        assert!(result.is_ok() || out.iter().all(|byte| *byte == 3));
        result
    };
    assert_eq!(run(8, size(2, 2), 4, size(1, 1)), Ok(()));
    assert_eq!(run(8, size(2, 2), 0, size(0, 5)), Ok(()));
    let empty = size(0, 2);
    assert_eq!(
        run(8, empty, 4, size(1, 1)),
        Err(ConvertError::EmptySource { size: empty })
    );
    assert!(matches!(
        run(7, size(2, 2), 4, size(1, 1)),
        Err(ConvertError::StrideTooSmall { .. })
    ));
    assert!(matches!(
        run(8, size(2, 3), 4, size(1, 1)),
        Err(ConvertError::BufferTooSmall { .. })
    ));
    assert!(matches!(
        run(8, size(2, 2), 7, size(1, 2)),
        Err(ConvertError::BufferTooSmall { .. })
    ));
    assert!(matches!(
        run(8, size(usize::MAX, 1), 4, size(1, 1)),
        Err(ConvertError::SizeOverflow { .. })
    ));
}
