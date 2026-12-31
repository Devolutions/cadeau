//! A made-up recording: a window with text that scrolls, a moving box with a gradient, some noise, and a cut.

/// Repeatable noise.
fn noise(x: usize, y: usize, seed: usize) -> usize {
    // 64 bits on all platforms.
    let [x, y, seed] = [x, y, seed].map(|value| value as u64);
    let value = x.wrapping_mul(0x9e37_79b1) ^ y.wrapping_mul(0x85eb_ca6b) ^ seed.wrapping_mul(0xc2b2_ae35);
    let value = (value ^ (value >> 15)) & 0xffff_ffff;
    ((value.wrapping_mul(0x2c1b_3c6d) >> 12) & 0xff) as usize
}

fn luma(x: usize, y: usize, width: usize, height: usize, time: usize) -> usize {
    // The last frames show something else.
    let cut = usize::from(time >= 9);
    let (left, top) = (width / 8 + 3 * time, height / 4 + time);
    if (left..left + width / 5).contains(&x) && (top..top + height / 4).contains(&y) {
        return 60 + (x - left) + (y - top) / 2;
    }
    if x > width * 3 / 4 && y > height * 3 / 4 {
        return 100 + noise(x, y, time) / 4;
    }
    if (width / 2..width * 9 / 10).contains(&x) && (height / 8..height * 5 / 8).contains(&y) {
        let line = y + 4 * time;
        let has_ink = line % 14 < 9 && noise(x / 2, line / 2, cut) > 150;
        return if has_ink { 30 } else { 235 };
    }
    90 + 40 * cut + (x + y) * 30 / (width + height)
}

/// The three planes of a frame, one after the other. The chroma has half of the width and height, rounded up.
pub fn frame(width: usize, height: usize, time: usize) -> Vec<u8> {
    let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
    let mut samples = Vec::with_capacity(width * height + 2 * chroma_width * chroma_height);
    for y in 0..height {
        samples.extend((0..width).map(|x| luma(x, y, width, height, time) as u8));
    }
    for plane in 0..2 {
        for y in 0..chroma_height {
            samples.extend((0..chroma_width).map(|x| {
                let luma = luma(x * 2, y * 2, width, height, time);
                (128 + luma / 8 * (1 - plane) + plane * (x * 20 / chroma_width)) as u8
            }));
        }
    }
    samples
}

/// The same recording in 4:4:4, with colored text: the ink of each line has its own color.
pub fn colored_frame(width: usize, height: usize, time: usize) -> Vec<u8> {
    let mut samples = Vec::with_capacity(3 * width * height);
    for y in 0..height {
        samples.extend((0..width).map(|x| luma(x, y, width, height, time) as u8));
    }
    for plane in 0..2 {
        for y in 0..height {
            samples.extend((0..width).map(|x| match luma(x, y, width, height, time) {
                30 => (40 + noise((y + 4 * time) / 14, plane, 7) * 3 / 4) as u8,
                luma => (128 + luma / 8 * (1 - plane) + plane * (x * 20 / width)) as u8,
            }));
        }
    }
    samples
}

/// Black and white squares without colors, with a size that changes every 64 samples.
///
/// With high quantizers, the inverse transforms of such pictures need more than 16 bits.
pub fn squares(width: usize, height: usize, time: usize) -> Vec<u8> {
    let chroma_size = width.div_ceil(2) * height.div_ceil(2);
    let mut samples = Vec::with_capacity(width * height + 2 * chroma_size);
    for y in 0..height {
        samples.extend((0..width).map(|x| {
            let size = [1, 2, 3, 4, 5, 7, 8, 16][(x / 64 + y / 64 * 3) % 8];
            let is_white = ((x + time) / size + y / size) % 2 == 1;
            u8::from(is_white) * 255
        }));
    }
    samples.resize(width * height + 2 * chroma_size, 128);
    samples
}

/// Small squares without colors that move diagonally: many parts of a frame are exactly as different from a block.
pub fn moving_squares(width: usize, height: usize, time: usize) -> Vec<u8> {
    let chroma_size = width.div_ceil(2) * height.div_ceil(2);
    let mut samples = Vec::with_capacity(width * height + 2 * chroma_size);
    for y in 0..height {
        samples.extend((0..width).map(|x| {
            let is_light = ((x + 13 * time) / 4 + (y + 7 * time) / 4) % 2 == 1;
            if is_light {
                235
            } else {
                20
            }
        }));
    }
    samples.resize(width * height + 2 * chroma_size, 128);
    samples
}

/// Noise everywhere.
pub fn all_noise(width: usize, height: usize, time: usize) -> Vec<u8> {
    let len = width * height + 2 * width.div_ceil(2) * height.div_ceil(2);
    (0..len).map(|i| noise(i % 1009, i / 1009, time) as u8).collect()
}
