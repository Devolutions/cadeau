//! Made-up recordings, for the checks and the measurements.
//!
//! They only use integers, so that they are the same everywhere.

/// What a recording shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// A window whose text scrolls sometimes, and a box that moves. The rest does not change.
    Desktop,
    /// Smooth shapes that move, with grain.
    Film,
    /// Another picture each time, without grain.
    Cuts,
}

impl Content {
    pub const ALL: [Self; 3] = [Self::Desktop, Self::Film, Self::Cuts];

    pub fn name(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Film => "film",
            Self::Cuts => "cuts",
        }
    }

    /// The picture number `time`, in BGRA.
    pub fn picture(self, width: usize, height: usize, time: usize) -> Vec<u8> {
        let mut pixels = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                let color = match self {
                    Self::Desktop => desktop([x, y], [width, height], time),
                    Self::Film => film([x, y], time),
                    Self::Cuts => cuts([x, y], time),
                };
                let [b, g, r] = color.map(|value| u8::try_from(value.min(255)).unwrap_or(u8::MAX));
                pixels.extend([b, g, r, 255]);
            }
        }
        pixels
    }
}

/// Makes everything outside of a disc transparent. The disc moves and has a soft edge. The colors do not change.
pub fn hide_outside_of_disc(picture: &mut [u8], width: usize, height: usize, time: usize) {
    /// Width of the edge, in pixels.
    const EDGE: usize = 8;

    let radius = width.min(height) / 3;
    let center = [width / 3 + 4 * time, height / 2];
    for (i, pixel) in picture.chunks_exact_mut(4).enumerate() {
        let (x, y) = ((i % width).abs_diff(center[0]), (i / width).abs_diff(center[1]));
        let distance = x * x + y * y; // Squared.
        let steps = (radius..radius + EDGE).filter(|radius| distance < radius * radius);
        pixel[3] = u8::try_from(steps.count() * 255 / EDGE).unwrap_or(u8::MAX);
    }
}

/// Repeatable noise, from 0 to 255.
fn noise(x: usize, y: usize, seed: usize) -> usize {
    // 32 bits on all platforms.
    let [x, y, seed] = [x, y, seed].map(|value| u32::try_from(value).unwrap_or(0));
    let value = x.wrapping_mul(0x9e37_79b1) ^ y.wrapping_mul(0x85eb_ca6b) ^ seed.wrapping_mul(0xc2b2_ae35);
    let value = (value ^ (value >> 15)).wrapping_mul(0x2c1b_3c6d);
    usize::from((value ^ (value >> 12)).to_le_bytes()[1])
}

/// Goes from 0 to `size` and back. It is smoother than a triangle.
fn wave(position: usize, size: usize) -> usize {
    let position = position % (2 * size);
    let up = position.min(2 * size - position);
    // 3t² - 2t³
    up * up * (3 * size - 2 * up) / (size * size)
}

fn desktop([x, y]: [usize; 2], [width, height]: [usize; 2], time: usize) -> [usize; 3] {
    let is_in =
        |left: usize, top: usize, w: usize, h: usize| (left..left + w).contains(&x) && (top..top + h).contains(&y);
    if is_in(width / 8 + 4 * time, height / 2 + 2 * time, width / 6, height / 6) {
        let shade = 60 + (y - height / 2 - 2 * time) / 2;
        return [shade + 90, shade + 20, shade];
    }
    let (left, top) = (width / 3, height / 8);
    if is_in(left, top, width / 2, height * 5 / 8) {
        if y < top + 20 {
            return [200, 120, 40];
        }
        let line = y + 14 * (time / 4);
        let has_ink = line % 14 < 9 && noise(x / 2, line / 2, line / 14) > 160;
        return if has_ink { [40, 30, 30] } else { [250, 250, 250] };
    }
    if y + 32 > height {
        return if x / 40 % 2 == 0 { [60, 50, 45] } else { [90, 80, 75] };
    }
    let shade = (x + y) * 60 / (width + height);
    [110 + shade, 70 + shade, 30 + shade / 2]
}

fn film([x, y]: [usize; 2], time: usize) -> [usize; 3] {
    let (x, y, grain) = (x + 3 * time, y + time, noise(x, y, time) / 24);
    let light = 30 + wave(x, 200) / 2 + wave(y, 140) / 3 + wave(x + 2 * y, 37) / 3 + grain;
    [
        light,
        light + wave(x + y, 90) / 4,
        light + wave(x + 500 - y % 500, 60) / 3,
    ]
}

fn cuts([x, y]: [usize; 2], time: usize) -> [usize; 3] {
    let (x, y) = (x + 377 * time, y + 211 * time);
    let light = 20 + wave(x, 50 + 30 * (time % 5)) / 2 + wave(y + x / 3, 70) + noise(x / 8, y / 8, time) / 8;
    [light + 20 * (time % 3), light, light + 15 * (time % 4)]
}
