//! What a user does on a remote desktop, with the areas that change.

// Not every program that uses this file needs everything, and the numbers are small.
#![allow(
    dead_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

/// Left, top, width and height, in samples of the luma.
pub(crate) type Area = [usize; 4];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scene {
    /// A letter for each frame.
    Typing,
    /// The text of a window scrolls.
    Scrolling,
    /// A window moves over the others.
    MovingWindow,
    /// A video plays in a part of the screen.
    Video,
    /// Every frame is another screen.
    NewScreen,
}

pub(crate) const SCENES: [Scene; 5] = [
    Scene::Typing,
    Scene::Scrolling,
    Scene::MovingWindow,
    Scene::Video,
    Scene::NewScreen,
];

/// The screen, in Y, U and V with half of the columns and rows for the colors.
#[derive(Debug, Clone)]
pub(crate) struct Desktop {
    scene: Scene,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) planes: [Vec<u8>; 3],
    /// The areas that the last step changed.
    pub(crate) changed: Vec<Area>,
    /// The areas that the last step copied from another place: the position before, and the area after.
    pub(crate) moved: Vec<([usize; 2], Area)>,
    time: usize,
    behind: [Vec<u8>; 3],
}

fn hash(values: [usize; 3]) -> u32 {
    let mut state = 0x9E37_79B9u32;
    for value in values {
        state = (state ^ value as u32).wrapping_mul(0x85EB_CA6B);
        state ^= state >> 13;
    }
    state.wrapping_mul(0xC2B2_AE35) ^ (state >> 16)
}

/// How dark a sample of a letter is, from 0 to 4: the letters have soft edges, as on a real screen.
fn ink(letter: u32, x: usize, y: usize) -> u8 {
    if !(3..13).contains(&y) || x >= 7 {
        return 0;
    }
    let is_stroke = |x: usize, y: usize| hash([letter as usize, x / 2, y / 3]) % 3 == 0;
    match (is_stroke(x, y), x > 0 && is_stroke(x - 1, y)) {
        (true, true) => 4,
        (true, false) => 3,
        (false, true) => 1,
        (false, false) => 0,
    }
}

const LETTER: [usize; 2] = [8, 18];

/// Color of a sample of a page of text. `text` distinguishes the pages.
fn page(text: usize, x: usize, y: usize) -> [u8; 3] {
    let (column, line) = (x / LETTER[0], y / LETTER[1]);
    let words = hash([text, column / 6, line]);
    let has_letter =
        line % 7 != 6 && column % 6 != 5 && words % 5 != 0 && column < 20 + (hash([text, line, 1]) % 90) as usize;
    let dark = if has_letter {
        ink(hash([text, column, line]) % 60, x % LETTER[0], y % LETTER[1])
    } else {
        0
    };
    // Some lines are links or keywords.
    let colors = match words % 11 {
        0 => [90, 190, 100],
        1 => [110, 100, 180],
        _ => [30, 128, 128],
    };
    let mix = |paper: u8, ink: u8| {
        ((usize::from(paper) * (4 - usize::from(dark)) + usize::from(ink) * usize::from(dark)) / 4) as u8
    };
    [mix(250, colors[0]), mix(128, colors[1]), mix(128, colors[2])]
}

/// Color of a sample of the background of the screen.
fn background(kind: usize, x: usize, y: usize) -> [u8; 3] {
    let shade = (x / 16 + y / 12 + 20 * kind) % 256;
    [
        (60 + shade / 4) as u8,
        (150 - shade / 16) as u8,
        (110 + shade / 16) as u8,
    ]
}

fn movie(x: usize, y: usize, time: usize) -> [u8; 3] {
    // Close to a sine, but the same on every computer.
    let wave = |turns: f64| {
        let t = 2.0 * (turns - turns.floor()) - 1.0;
        -4.0 * t * (1.0 - t.abs())
    };
    let noise = f64::from(hash([x, y, time]) % 5);
    let (x, y) = (x as f64 + time as f64 * 1.3, y as f64 - time as f64 * 0.7);
    let shape = wave(x / 69.0) * wave(y / 107.0) * 60.0 + wave((x + y) / 31.0) * 18.0 + wave(x / 440.0) * 30.0;
    [
        (128.0 + shape + noise) as u8,
        (128.0 + wave(x / 251.0) * 30.0) as u8,
        (128.0 + wave(y / 188.0) * 40.0) as u8,
    ]
}

impl Desktop {
    /// The screen before the first step. The sizes must be even.
    pub(crate) fn new(scene: Scene, [width, height]: [usize; 2]) -> Self {
        let mut desktop = Desktop {
            scene,
            width,
            height,
            planes: [
                vec![0; width * height],
                vec![0; width * height / 4],
                vec![0; width * height / 4],
            ],
            changed: Vec::new(),
            moved: Vec::new(),
            time: 0,
            behind: Default::default(),
        };
        desktop.draw_screen(0);
        if scene == Scene::MovingWindow {
            desktop.behind = desktop.planes.clone();
            desktop.draw_window(desktop.window_position());
        }
        desktop
    }

    fn fill(&mut self, [left, top, width, height]: Area, color: impl Fn(usize, usize) -> [u8; 3]) {
        for y in top..(top + height).min(self.height) {
            for x in left..(left + width).min(self.width) {
                let [luma, cb, cr] = color(x, y);
                self.planes[0][y * self.width + x] = luma;
                if x % 2 == 0 && y % 2 == 0 {
                    let at = y / 2 * (self.width / 2) + x / 2;
                    self.planes[1][at] = cb;
                    self.planes[2][at] = cr;
                }
            }
        }
    }

    fn copy(from: &[Vec<u8>; 3], to: &mut [Vec<u8>; 3], width: usize, [from_x, from_y]: [usize; 2], area: Area) {
        for (p, (from, to)) in from.iter().zip(to).enumerate() {
            let half = usize::from(p > 0);
            let stride = width >> half;
            let [x, y, columns, rows] = area.map(|value| value >> half);
            let (from_x, from_y) = (from_x >> half, from_y >> half);
            for row in 0..rows {
                let source = &from[(from_y + row) * stride + from_x..][..columns];
                to[(y + row) * stride + x..][..columns].copy_from_slice(source);
            }
        }
    }

    /// The area of the text of the main window.
    fn text_area(&self) -> Area {
        let [width, height] = [self.width, self.height];
        [
            (width / 16) & !1,
            (height / 10) & !1,
            (width * 5 / 8) & !1,
            (height * 3 / 4) & !1,
        ]
    }

    fn draw_screen(&mut self, kind: usize) {
        let [width, height] = [self.width, self.height];
        self.fill([0, 0, width, height], |x, y| background(kind, x, y));
        let [left, top, columns, rows] = self.text_area();
        self.fill([left, top - 32, columns, 32], |_, _| [90, 170, 110]);
        self.fill([left, top, columns, rows], |x, y| page(kind, x - left, y - top));
        // A smaller window at the right, and the bar at the bottom.
        let x = left + columns + 40;
        self.fill([x, height / 4, (width - x) * 3 / 4, height / 2], |_, y| {
            if y % 48 < 24 {
                [235, 128, 128]
            } else {
                [215, 132, 126]
            }
        });
        self.fill([0, height - 40, width, 40], |x, _| {
            if x % 60 < 36 {
                [50, 140, 120]
            } else {
                [25, 128, 128]
            }
        });
    }

    fn window_size(&self) -> [usize; 2] {
        [(self.width / 3) & !1, (self.height / 3) & !1]
    }

    fn window_position(&self) -> [usize; 2] {
        // By an even distance, for the colors.
        let step = self.time % 60;
        let step = if step < 30 { step } else { 60 - step };
        [(self.width / 8 + step * 14) & !1, (self.height / 6 + step * 6) & !1]
    }

    fn draw_window(&mut self, [left, top]: [usize; 2]) {
        let [width, height] = self.window_size();
        self.fill([left, top, width, height], |x, y| {
            if y - top < 32 {
                [100, 180, 100]
            } else {
                page(77, x - left, y - top - 32)
            }
        });
    }

    /// Makes the next screen.
    pub(crate) fn step(&mut self) {
        self.time += 1;
        self.changed.clear();
        self.moved.clear();
        let time = self.time;
        let [left, top, columns, rows] = self.text_area();
        match self.scene {
            Scene::Typing => {
                let per_line = columns / LETTER[0] - 2;
                let (column, line) = (time % per_line, 6 + time / per_line);
                let area = [
                    left + column * LETTER[0],
                    top + line * LETTER[1],
                    2 * LETTER[0],
                    LETTER[1],
                ];
                self.fill(area, |x, y| {
                    let (x, y) = (x - area[0], y - area[1]);
                    // The letter, then the cursor.
                    let dark = if x < LETTER[0] {
                        ink(hash([time, 5, 5]) % 60, x, y)
                    } else {
                        4 * u8::from(x < LETTER[0] + 2)
                    };
                    [250 - dark * 55, 128, 128]
                });
                self.changed.push(area);
            }
            Scene::Scrolling => {
                let distance = 3 * LETTER[1];
                let area = [left, top, columns, rows - distance];
                let from = self.planes.clone();
                Self::copy(&from, &mut self.planes, self.width, [left, top + distance], area);
                let new = [left, top + rows - distance, columns, distance];
                self.fill(new, |x, y| page(0, x - left, y - top + time * distance));
                self.moved.push(([left, top + distance], area));
                self.changed.push([left, top, columns, rows]);
            }
            Scene::MovingWindow => {
                self.time -= 1;
                let old = self.window_position();
                self.time += 1;
                let new = self.window_position();
                let [width, height] = self.window_size();
                let from = self.planes.clone();
                let behind = std::mem::take(&mut self.behind);
                Self::copy(
                    &behind,
                    &mut self.planes,
                    self.width,
                    old,
                    [old[0], old[1], width, height],
                );
                self.behind = behind;
                Self::copy(
                    &from,
                    &mut self.planes,
                    self.width,
                    old,
                    [new[0], new[1], width, height],
                );
                self.moved.push((old, [new[0], new[1], width, height]));
                self.changed.push([old[0], old[1], width, height]);
                self.changed.push([new[0], new[1], width, height]);
            }
            Scene::Video => {
                let [width, height] = [(self.width / 3) & !1, (self.height / 3) & !1];
                let area = [(self.width / 2) & !1, (self.height / 5) & !1, width, height];
                self.fill(area, |x, y| movie(x, y, time));
                self.changed.push(area);
            }
            Scene::NewScreen => {
                self.draw_screen(time);
                self.changed.push([0, 0, self.width, self.height]);
            }
        }
    }
}
