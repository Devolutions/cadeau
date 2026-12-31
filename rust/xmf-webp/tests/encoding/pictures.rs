//! Pictures made by the tests.

/// Numbers that are always the same ones.
pub(crate) struct Random(u32);

impl Random {
    pub(crate) fn new(seed: u32) -> Self {
        Self(seed)
    }

    /// Returns a number less than `end`.
    pub(crate) fn below(&mut self, end: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x915f_77f5).wrapping_add(0x3c6e_f35f);
        ((u64::from(self.0) * u64::from(end)) >> 32) as u32
    }
}

/// What a picture looks like.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Style {
    /// One color.
    Plain,
    /// Rectangles of the given number of colors.
    Windows(u32),
    /// Smooth colors, with noise that is less than this.
    Gradient(u32),
    /// Small signs that are often the same, on a plain background.
    Text,
    /// Everything together, with transparent parts.
    Mixed,
}

pub(crate) const STYLES: [Style; 11] = [
    Style::Plain,
    Style::Windows(2),
    Style::Windows(4),
    Style::Windows(13),
    Style::Windows(40),
    Style::Windows(256),
    Style::Windows(2000),
    Style::Gradient(1),
    Style::Gradient(20),
    Style::Text,
    Style::Mixed,
];

fn draw_windows(pixels: &mut [u32], width: u32, count: u32, random: &mut Random) {
    let height = pixels.len() as u32 / width;
    // The colors are not random numbers, because their order matters.
    let color = |index: u32| 0xff00_0000 | index.wrapping_mul(0x0003_1f07) & 0x00ff_ffff;
    for _ in 0..count.max(20) {
        let (x, y) = (random.below(width), random.below(height));
        let (right, bottom) = (x + random.below(width - x) + 1, y + random.below(height - y) + 1);
        let color = color(random.below(count));
        for row in pixels.chunks_mut(width as usize).take(bottom as usize).skip(y as usize) {
            row[x as usize..right as usize].fill(color);
        }
    }
}

fn draw_gradient(pixels: &mut [u32], width: u32, noise: u32, random: &mut Random) {
    for (i, pixel) in (0..).zip(pixels) {
        let (x, y) = (i % width, i / width);
        let mut component = |value: u32| (value + random.below(noise)) & 0xff;
        let (red, green, blue) = (component(x), component(x / 2 + y), component(255 - y % 256));
        *pixel = 0xff00_0000 | red << 16 | green << 8 | blue;
    }
}

fn draw_text(pixels: &mut [u32], width: u32, random: &mut Random) {
    let signs: Vec<[u32; 8]> = (0..12)
        .map(|_| core::array::from_fn(|_| random.below(64) & random.below(64)))
        .collect();
    let height = pixels.len() as u32 / width;
    for y in (2..height.saturating_sub(8)).step_by(11) {
        for x in (3..width.saturating_sub(7)).step_by(7) {
            let sign = signs[random.below(12) as usize];
            for (row, bits) in (y..).zip(sign) {
                for column in (0..6).filter(|column| bits >> column & 1 == 1) {
                    let gray = 0x20 * (column % 3);
                    pixels[(row * width + x + column) as usize] = 0xff00_0000 | (gray * 0x0001_0101);
                }
            }
        }
    }
}

/// Draws a picture, and returns its bytes.
pub(crate) fn draw(style: Style, width: u32, height: u32, seed: u32) -> Vec<u8> {
    let mut random = Random::new(seed);
    let mut pixels = vec![0xffee_eeeeu32; width as usize * height as usize];
    match style {
        Style::Plain => {}
        Style::Windows(count) => draw_windows(&mut pixels, width, count, &mut random),
        Style::Gradient(noise) => draw_gradient(&mut pixels, width, noise, &mut random),
        Style::Text => draw_text(&mut pixels, width, &mut random),
        Style::Mixed => {
            draw_windows(&mut pixels, width, 5, &mut random);
            let half = height / 2 * width;
            draw_gradient(&mut pixels[half as usize..], width, 3, &mut random);
            draw_text(&mut pixels, width, &mut random);
            for (i, pixel) in (0..).zip(&mut pixels) {
                let (x, y) = (i % width, i / width);
                if x < y {
                    *pixel = *pixel & 0x00ff_ffff | ((x * 8) & 0xff) << 24;
                }
            }
        }
    }
    pixels.into_iter().flat_map(u32::to_le_bytes).collect()
}
