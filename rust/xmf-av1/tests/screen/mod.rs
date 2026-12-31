//! Draws made-up screens, to test and measure encoders without a recording of a real one.

use std::ops::Range;

/// What happens on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    /// Someone writes in an editor. Little changes, and often nothing.
    Typing,
    /// A page of text moves up, and sometimes stops.
    Scrolling,
    /// A window is dragged over other ones.
    Dragging,
    /// Everything changes every second.
    Switching,
    /// A film plays in a part of the screen.
    Film,
    /// The output of commands moves up. The same few lines come again and again.
    Terminal,
}

impl Scene {
    pub const ALL: [Self; 6] = [
        Self::Typing,
        Self::Scrolling,
        Self::Dragging,
        Self::Switching,
        Self::Film,
        Self::Terminal,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Typing => "typing",
            Self::Scrolling => "scrolling",
            Self::Dragging => "dragging",
            Self::Switching => "switching",
            Self::Film => "film",
            Self::Terminal => "terminal",
        }
    }
}

type Colour = [u8; 3];

const PAPER: Colour = [255, 255, 255];
const INKS: [Colour; 5] = [[30, 30, 30], [0, 0, 200], [160, 20, 20], [0, 120, 60], [110, 110, 110]];
const GLYPH_WIDTH: i32 = 8;
const LINE_HEIGHT: i32 = 18;

/// Mixes the bits of a number.
fn mix(value: u32) -> u32 {
    let value = (value ^ value >> 16).wrapping_mul(0x45D9_F3B5);
    let value = (value ^ value >> 15).wrapping_mul(0x2C1B_3C6D);
    value ^ value >> 16
}

/// Draws a scene. All the frames only depend on the scene, the size and the number of the frame.
#[derive(Debug, Clone)]
pub struct Screen {
    scene: Scene,
    width: usize,
    height: usize,
    pixels: Vec<Colour>,
    frame: u32,
}

impl Screen {
    pub fn new(scene: Scene, width: usize, height: usize) -> Self {
        Self {
            scene,
            width,
            height,
            pixels: vec![PAPER; width * height],
            frame: 0,
        }
    }

    /// Draws the next frame. Returns its Y, U and V planes one after the other, with 4:2:0 subsampling.
    pub fn next_frame(&mut self) -> Vec<u8> {
        let (width, height) = (self.width as i32, self.height as i32);
        let frame = self.frame as i32;
        match self.scene {
            Scene::Typing => {
                self.editor(0, 0, 0..height);
                let written = frame * 2 / 3;
                self.text(300, height / 2, 7, 0..written.min(width / GLYPH_WIDTH), INKS[0]);
                if frame % 10 < 5 {
                    let x = 300 + written * GLYPH_WIDTH;
                    self.rectangle(x..x + 2, height / 2..height / 2 + 16, INKS[0]);
                }
            }
            Scene::Scrolling => {
                // Moves for two seconds of three.
                let steps = frame / 30 * 20 + (frame % 30).min(20);
                self.editor(0, steps * 3 * LINE_HEIGHT / 2, 0..height);
            }
            Scene::Dragging => {
                self.desktop();
                let angle = f64::from(frame) / 12.0;
                let x = (f64::from(width) * (0.3 + 0.2 * angle.cos())) as i32;
                let y = (f64::from(height) * (0.3 + 0.2 * angle.sin())) as i32;
                self.window(x, y, width / 3, height / 3, 5);
            }
            Scene::Switching => {
                let page = frame as u32 / 10;
                if page % 2 == 0 {
                    self.editor(page, 0, 0..height);
                } else {
                    self.desktop();
                    self.window(width / 8, height / 8, width * 3 / 4, height * 3 / 4, page);
                }
            }
            Scene::Film => {
                self.desktop();
                self.film(width / 4..width * 3 / 4, height / 4..height * 3 / 4);
            }
            // Moves by 1 to 3 lines, and stops for one second of three.
            Scene::Terminal => {
                let lines = (0..frame).filter(|frame| frame % 30 < 20).map(|frame| 1 + frame % 3);
                self.terminal(lines.sum());
            }
        }
        self.frame += 1;
        self.to_i420()
    }

    fn rectangle(&mut self, x: Range<i32>, y: Range<i32>, colour: Colour) {
        let limit = |range: Range<i32>, end: usize| {
            range.start.clamp(0, end as i32) as usize..range.end.clamp(0, end as i32) as usize
        };
        let (x, y) = (limit(x, self.width), limit(y, self.height));
        if x.start < x.end {
            for row in y {
                self.pixels[row * self.width..][x.clone()].fill(colour);
            }
        }
    }

    /// Blends a colour with a pixel. `weight` is up to 255.
    fn blend(&mut self, x: i32, y: i32, colour: Colour, weight: u32) {
        if (0..self.width as i32).contains(&x) && (0..self.height as i32).contains(&y) {
            let pixel = &mut self.pixels[y as usize * self.width + x as usize];
            for (old, new) in pixel.iter_mut().zip(colour) {
                *old = ((u32::from(*old) * (255 - weight) + u32::from(new) * weight) / 255) as u8;
            }
        }
    }

    /// Draws a character: a few strokes with soft edges.
    fn glyph(&mut self, left: i32, top: i32, character: u32, colour: Colour) {
        const COLUMNS: [i32; 3] = [1, 3, 5];
        const ROWS: [i32; 3] = [3, 8, 13];
        let shape = mix(character + 1);
        for (index, x) in COLUMNS.into_iter().enumerate() {
            if shape >> index & 1 == 1 {
                let (start, end) = if shape >> (index + 3) & 1 == 1 {
                    (3, 14)
                } else {
                    (7, 14)
                };
                for y in start..end {
                    self.blend(left + x, top + y, colour, 255);
                    self.blend(left + x + 1, top + y, colour, 40 + (shape >> 24 & 0x7F));
                }
            }
        }
        for (index, y) in ROWS.into_iter().enumerate() {
            if shape >> (index + 8) & 3 != 0 {
                for x in 1..6 {
                    self.blend(left + x, top + y, colour, 220);
                    self.blend(left + x, top + y + 1, colour, 60);
                }
            }
        }
    }

    /// Draws some characters of a line. There are spaces between the words.
    fn text(&mut self, left: i32, top: i32, line: u32, characters: Range<i32>, colour: Colour) {
        if !(-LINE_HEIGHT..self.height as i32).contains(&top) {
            return;
        }
        for index in characters {
            let value = mix(line.wrapping_mul(977).wrapping_add(index as u32));
            if value % 6 != 0 {
                self.glyph(left + index * GLYPH_WIDTH, top, value >> 8 & 63, colour);
            }
        }
    }

    /// An editor with a list of files, and a page that starts `scroll` rows after its first line.
    fn editor(&mut self, page: u32, scroll: i32, rows: Range<i32>) {
        const LIST_WIDTH: i32 = 240;
        const TITLE_HEIGHT: i32 = 36;

        let (width, height) = (self.width as i32, self.height as i32);
        self.rectangle(LIST_WIDTH..width, rows.clone(), PAPER);
        let first_line = scroll / LINE_HEIGHT;
        for line in first_line..first_line + height / LINE_HEIGHT + 2 {
            let value = mix(page * 7919 + line as u32);
            let top = line * LINE_HEIGHT - scroll;
            let indent = (value % 5) as i32 * 4;
            let length = (value >> 8) as i32 % 70;
            if length > 8 {
                let ink = INKS[(value >> 20) as usize % INKS.len()];
                self.text(
                    LIST_WIDTH + 60,
                    top,
                    page * 7919 + line as u32,
                    indent..indent + length,
                    ink,
                );
            }
            self.text(LIST_WIDTH + 8, top, line as u32 / 10, 0..4, INKS[4]);
        }
        self.rectangle(0..LIST_WIDTH, rows, [243, 243, 243]);
        for line in 0..height / LINE_HEIGHT {
            let length = 8 + (mix(line as u32 + 5000) % 16) as i32;
            self.text(
                12,
                TITLE_HEIGHT + 8 + line * LINE_HEIGHT,
                line as u32 + 5000,
                0..length,
                INKS[0],
            );
        }
        self.rectangle(0..width, 0..TITLE_HEIGHT, [0, 90, 158]);
        self.text(12, 10, page + 9000, 0..30, PAPER);
    }

    /// A terminal whose lines have the same start and one of a few ends.
    fn terminal(&mut self, first_line: i32) {
        const PROMPT_LENGTH: i32 = 18;

        let (width, height) = (self.width as i32, self.height as i32);
        self.rectangle(0..width, 0..height, [12, 12, 12]);
        for line in 0..=height / LINE_HEIGHT {
            let command = mix((first_line + line) as u32) % 5;
            let top = line * LINE_HEIGHT;
            self.text(4, top, 700, 0..PROMPT_LENGTH, [20, 200, 90]);
            let left = 4 + (PROMPT_LENGTH + 1) * GLYPH_WIDTH;
            self.text(left, top, 701 + command, 0..10 + 9 * command as i32, [204, 204, 204]);
        }
    }

    /// A background with a soft gradient, and two windows.
    fn desktop(&mut self) {
        let (width, height) = (self.width, self.height);
        for (index, pixel) in self.pixels.iter_mut().enumerate() {
            let (x, y) = (index % width, index / width);
            *pixel = [
                (20 + 60 * y / height) as u8,
                (60 + 80 * x / width) as u8,
                (120 + 80 * (x + y) / (width + height)) as u8,
            ];
        }
        let (width, height) = (width as i32, height as i32);
        self.window(width / 20, height / 16, width / 2, height / 2, 1);
        self.window(width / 2, height / 3, width * 2 / 5, height / 2, 2);
        self.rectangle(0..width, height - 40..height, [32, 32, 32]);
    }

    fn window(&mut self, left: i32, top: i32, width: i32, height: i32, page: u32) {
        let border = 1;
        self.rectangle(
            left - border..left + width + border,
            top - border..top + height + border,
            [90, 90, 90],
        );
        self.rectangle(left..left + width, top..top + height, PAPER);
        self.rectangle(left..left + width, top..top + 28, [225, 232, 240]);
        self.text(
            left + 10,
            top + 6,
            page + 800,
            0..(width / GLYPH_WIDTH - 4).min(24),
            INKS[0],
        );
        for line in 0..(height - 40) / LINE_HEIGHT {
            let value = mix(page * 131 + line as u32);
            let length = (value >> 8) as i32 % (width / GLYPH_WIDTH - 2).max(1);
            let ink = INKS[(value >> 20) as usize % INKS.len()];
            self.text(
                left + 8,
                top + 34 + line * LINE_HEIGHT,
                page * 131 + line as u32,
                0..length,
                ink,
            );
        }
    }

    /// Soft shapes that move, with some noise.
    fn film(&mut self, x: Range<i32>, y: Range<i32>) {
        let time = self.frame as f32 / 10.0;
        for row in y {
            for column in x.clone() {
                let (u, v) = (column as f32 / 40.0, row as f32 / 40.0);
                let light = (u + time).sin() + (v * 1.3 - time * 0.7).cos() + ((u + v) * 0.6 + time * 0.4).sin();
                let noise = mix(self.frame * 65_537 + (row * 4096 + column) as u32) % 9;
                let level = 110.0 + 35.0 * light + noise as f32;
                let colour = [level * 1.1, level, level * 0.8].map(|value| value as u8);
                self.blend(column, row, colour, 255);
            }
        }
    }

    /// Converts with the factors of BT.709, for the limited range.
    fn to_i420(&self) -> Vec<u8> {
        let (width, height) = (self.width, self.height);
        let luma = self.pixels.iter().map(|&[r, g, b]| {
            let sum = 47 * u32::from(r) + 157 * u32::from(g) + 16 * u32::from(b);
            (16 + ((sum + 128) >> 8)) as u8
        });
        let mut out: Vec<u8> = luma.collect();
        let factors: [[i32; 3]; 2] = [[-26, -87, 112], [112, -102, -10]];
        for [by_r, by_g, by_b] in factors {
            for y in (0..height).step_by(2) {
                for x in (0..width).step_by(2) {
                    let last = (width - 1, height - 1);
                    let places = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)];
                    let sums = places.map(|(x, y)| {
                        let [r, g, b] = self.pixels[y.min(last.1) * width + x.min(last.0)].map(i32::from);
                        by_r * r + by_g * g + by_b * b
                    });
                    out.push((128 + ((sums.iter().sum::<i32>() + 512) >> 10)) as u8);
                }
            }
        }
        out
    }
}
