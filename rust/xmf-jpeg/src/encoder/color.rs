//! Values of the components, from the pixels.

use wide::{i16x8, i32x4, u8x16};

use crate::pixels::PIXEL_LEN;
use crate::simd::{load, narrow_i32};

/// Number of pixels that are converted at once.
const GROUP: usize = 16;

/// Converts blue, green, red and alpha bytes to YCbCr, exactly as the C code of libjpeg.
///
/// The rows of `out` have a multiple of 16 values. The last pixel is repeated until their end.
pub(super) fn convert(pixels: &[u8], out: [&mut [u8]; 3]) {
    let [ys, cbs, crs] = out;
    let mut outs = ys
        .chunks_exact_mut(GROUP)
        .zip(cbs.chunks_exact_mut(GROUP))
        .zip(crs.chunks_exact_mut(GROUP));
    let mut groups = pixels.chunks_exact(GROUP * PIXEL_LEN);
    let mut store = |group: &[u8]| {
        if let Some(((y, cb), cr)) = outs.next() {
            let values = convert_group(group);
            y.copy_from_slice(&values[0].to_array());
            cb.copy_from_slice(&values[1].to_array());
            cr.copy_from_slice(&values[2].to_array());
        }
    };
    for group in &mut groups {
        store(group);
    }
    let rest = groups.remainder();
    let mut end = pixels.len() / PIXEL_LEN;
    if !rest.is_empty() {
        let mut group = [0; GROUP * PIXEL_LEN];
        for pixel in group.chunks_exact_mut(PIXEL_LEN) {
            pixel.copy_from_slice(&rest[rest.len() - PIXEL_LEN..]);
        }
        group[..rest.len()].copy_from_slice(rest);
        store(&group);
        end = end.next_multiple_of(GROUP);
    }
    for row in [ys, cbs, crs] {
        let last = row[end - 1];
        row[end..].fill(last);
    }
}

#[inline(always)]
fn convert_group(pixels: &[u8]) -> [u8x16; 3] {
    let quarter = |start: usize| {
        let pixels: i32x4 = bytemuck::cast(load(pixels, start));
        // Blue and red, then green twice, as numbers of 16 bits.
        let blue_red = pixels & i32x4::splat(0x00ff_00ff);
        let green = (pixels >> 8) & i32x4::splat(0xff);
        let greens = green | (green << 16);
        let differences = bytemuck::cast::<_, i16x8>(blue_red) - bytemuck::cast::<_, i16x8>(greens);
        // The factors of the three colors have a known sum, so those of green are not needed.
        let dot = |blue: i16, red: i16| differences.dot(i16x8::new([blue, red, blue, red, blue, red, blue, red]));
        let center = i32x4::splat((128 << 16) + (1 << 15) - 1);
        [
            // 0.114 and 0.299.
            ((dot(7471, 19595) + i32x4::splat(1 << 15)) >> 16) + green,
            // 0.5 and -0.16874: the largest number has no positive version.
            (center - dot(-32768, 11059)) >> 16,
            // -0.08131 and 0.5.
            (center - dot(5329, -32768)) >> 16,
        ]
    };
    let quarters = [quarter(0), quarter(16), quarter(32), quarter(48)];
    core::array::from_fn(|i| {
        u8x16::narrow_i16x8(
            narrow_i32(quarters[0][i], quarters[1][i]),
            narrow_i32(quarters[2][i], quarters[3][i]),
        )
    })
}

/// Halves the width of a row, whose length is a multiple of 32.
///
/// The averages are rounded up or down in turn, as in libjpeg.
pub(super) fn halve_width(row: &[u8], out: &mut [u8]) {
    let bias = i16x8::new([0, 1, 0, 1, 0, 1, 0, 1]);
    for (group, out) in row.chunks_exact(32).zip(out.chunks_exact_mut(16)) {
        let half = |start| (sums(load(group, start)) + bias) >> 1;
        out.copy_from_slice(&u8x16::narrow_i16x8(half(0), half(16)).to_array());
    }
}

/// Makes a row from two ones that are twice as wide. See [`halve_width`].
pub(super) fn halve(rows: [&[u8]; 2], out: &mut [u8]) {
    let bias = i16x8::new([1, 2, 1, 2, 1, 2, 1, 2]);
    let rows = rows[0].chunks_exact(32).zip(rows[1].chunks_exact(32));
    for ((above, below), out) in rows.zip(out.chunks_exact_mut(16)) {
        let half = |start| (sums(load(above, start)) + sums(load(below, start)) + bias) >> 2;
        out.copy_from_slice(&u8x16::narrow_i16x8(half(0), half(16)).to_array());
    }
}

/// Adds the bytes of each pair.
#[inline(always)]
fn sums(values: u8x16) -> i16x8 {
    let values: i16x8 = bytemuck::cast(values);
    let mask = i16x8::splat(0xff);
    (values & mask) + ((values >> 8) & mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn converted(pixels: &[u8], len: usize) -> [Vec<u8>; 3] {
        let mut rows = [(); 3].map(|()| vec![1; len]);
        let [y, cb, cr] = &mut rows;
        convert(pixels, [y, cb, cr]);
        rows
    }

    /// The tables of libjpeg.
    fn expected(blue: u8, green: u8, red: u8) -> [u8; 3] {
        let fixed = |value: f64| (value * 65536.0 + 0.5) as i32;
        let [b, g, r] = [blue, green, red].map(i32::from);
        let center = (128 << 16) + (1 << 15) - 1;
        [
            fixed(0.299) * r + fixed(0.587) * g + fixed(0.114) * b + (1 << 15),
            -fixed(0.16874) * r - fixed(0.33126) * g + fixed(0.5) * b + center,
            fixed(0.5) * r - fixed(0.41869) * g - fixed(0.08131) * b + center,
        ]
        .map(|value| (value >> 16) as u8)
    }

    #[test]
    fn all_colors_are_those_of_the_reference() {
        for blue in (0..=255).step_by(5) {
            for green in 0..=255 {
                let pixels: Vec<u8> = (0..=255).flat_map(|red| [blue, green, red, green]).collect();
                let rows = converted(&pixels, 256);
                for red in 0..=255 {
                    let values = [&rows[0], &rows[1], &rows[2]].map(|row| row[usize::from(red)]);
                    assert_eq!(values, expected(blue, green, red), "{blue} {green} {red}");
                }
            }
        }
    }

    #[test]
    fn last_pixel_is_repeated() {
        for width in 1..=64 {
            let pixels: Vec<u8> = (0..width * 4).map(|i| i as u8).collect();
            let rows = converted(&pixels, 64);
            for x in 0..64 {
                let start = 4 * x.min(width - 1) as u8;
                let values = [&rows[0], &rows[1], &rows[2]].map(|row| row[x]);
                assert_eq!(values, expected(start, start + 1, start + 2));
            }
        }
    }

    #[test]
    fn averages_are_rounded_in_turn() {
        let row = |factor: usize| -> Vec<u8> { (0..64).map(|i| ((i * factor) >> 3) as u8).collect() };
        let rows = [row(301), row(77)];
        let mut halves = [[0; 32]; 2];
        halve_width(&rows[0], &mut halves[0]);
        halve([&rows[0], &rows[1]], &mut halves[1]);
        for x in 0..32 {
            let sum = |row: &[u8]| u16::from(row[2 * x]) + u16::from(row[2 * x + 1]);
            let turn = x as u16 % 2;
            assert_eq!(u16::from(halves[0][x]), (sum(&rows[0]) + turn) / 2);
            assert_eq!(u16::from(halves[1][x]), (sum(&rows[0]) + sum(&rows[1]) + 1 + turn) / 4);
        }
    }
}
