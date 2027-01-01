//! What a user does on a remote desktop. The text has colored edges, as on a real screen.

use xmf_desktop::{MovedRect, Rect, Source};

pub(crate) const PIXEL: usize = 4;
const LETTER: [usize; 2] = [8, 18];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scene {
    /// A letter for each frame.
    Typing,
    /// The text of a window scrolls by one line.
    Scrolling,
    /// A window moves over the others.
    MovingWindow,
    /// A video plays in a quarter of the screen.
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

pub(crate) fn hash(values: [usize; 3]) -> usize {
    values.iter().fold(0x9E37_79B9, |state, value| {
        let state = ((state ^ (value & 0xFFFF_FFFF)) * 0x85EB_CA6B) & 0xFFFF_FFFF;
        state ^ (state >> 13)
    })
}

/// How dark one third of a pixel of a letter is, from 0 to 2.
fn ink(letter: usize, x: usize, y: usize) -> usize {
    if !(3..14).contains(&y) || x >= 3 * 7 {
        return 0;
    }
    let is_stroke = |x: usize| hash([letter, x / 4, y / 3]) % 3 == 0;
    usize::from(is_stroke(x)) + usize::from(is_stroke(x + 1))
}

fn byte(value: usize) -> u8 {
    value.min(255).to_le_bytes()[0]
}

/// A page of text, in B, G and R.
fn page(text: usize, x: usize, y: usize) -> [u8; 3] {
    let (column, line) = (x / LETTER[0], y / LETTER[1]);
    let word = hash([text, column / 6, line]);
    if line % 7 == 6 || column % 6 == 5 || word % 5 == 0 {
        return [255; 3];
    }
    let color = [[30, 30, 30], [200, 80, 0], [40, 40, 200]][[0, 0, 0, 0, 1, 2][word % 6]];
    let letter = hash([text, column, line]) % 60;
    // Blue is the last third of a pixel.
    [0, 1, 2].map(|channel| {
        let dark = ink(letter, 3 * (x % LETTER[0]) + 2 - channel, y % LETTER[1]);
        byte((255 * (2 - dark) + color[channel] * dark) / 2)
    })
}

fn movie(x: usize, y: usize, time: usize) -> [u8; 3] {
    let wave = |value: usize| (value % 128).abs_diff(64) * 3;
    let noise = hash([x, y, time]) % 7;
    [
        byte(wave(x + 7 * time) + noise),
        byte(wave(2 * y + 3 * time) + noise),
        byte(wave(x + y + 5 * time) + noise),
    ]
}

/// The screen.
#[derive(Debug, Clone)]
pub(crate) struct Desktop {
    scene: Scene,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) data: Vec<u8>,
    /// What the last step changed, and what it moved.
    pub(crate) changed: Vec<Rect>,
    pub(crate) moved: Vec<MovedRect>,
    time: usize,
}

impl Desktop {
    pub(crate) fn new(scene: Scene, [width, height]: [usize; 2]) -> Self {
        let mut desktop = Self {
            scene,
            width,
            height,
            data: vec![0; width * height * PIXEL],
            changed: Vec::new(),
            moved: Vec::new(),
            time: 0,
        };
        desktop.draw(desktop.whole(), |x, y| page(0, x, y));
        desktop
    }

    pub(crate) fn whole(&self) -> Rect {
        let (width, height) = (self.width, self.height);
        Rect {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    pub(crate) fn source(&self) -> Source<'_> {
        Source {
            data: &self.data,
            stride: self.width * PIXEL,
            width: self.width,
            height: self.height,
        }
    }

    pub(crate) fn draw(&mut self, area: Rect, color: impl Fn(usize, usize) -> [u8; 3]) {
        let rows = self.data.chunks_exact_mut(self.width * PIXEL).enumerate();
        for (y, row) in rows.skip(area.y).take(area.height) {
            let pixels = row.chunks_exact_mut(PIXEL).enumerate();
            for (x, pixel) in pixels.skip(area.x).take(area.width) {
                pixel[..3].copy_from_slice(&color(x, y));
            }
        }
    }

    /// Draws the next frame.
    pub(crate) fn step(&mut self) {
        self.time += 1;
        self.moved.clear();
        let (width, height, time) = (self.width, self.height, self.time);
        let window = Rect {
            x: width / 8,
            y: height / 8,
            width: width / 2,
            height: height * 5 / 8,
        };
        self.changed = match self.scene {
            Scene::Typing => {
                let columns = window.width / LETTER[0];
                let letter = Rect {
                    x: (window.x / LETTER[0] + time % columns) * LETTER[0],
                    y: (window.y / LETTER[1] + time / columns) * LETTER[1],
                    width: LETTER[0],
                    height: LETTER[1],
                };
                self.draw(letter, |x, y| page(1, x, y));
                vec![letter]
            }
            Scene::Scrolling => {
                self.draw(window, |x, y| page(1, x, y + time * LETTER[1]));
                self.moved.push(MovedRect {
                    from: [window.x, window.y + LETTER[1]],
                    to: Rect {
                        height: window.height - LETTER[1],
                        ..window
                    },
                });
                vec![window]
            }
            Scene::MovingWindow => {
                let position = |time: usize| Rect {
                    x: 7 * time % (width / 2),
                    y: 3 * time % (height / 4),
                    ..window
                };
                let (from, to) = (position(time - 1), position(time));
                self.draw(from, |x, y| page(0, x, y));
                self.draw(to, |x, y| page(1, x - to.x, y - to.y));
                self.moved.push(MovedRect {
                    from: [from.x, from.y],
                    to,
                });
                vec![from, to]
            }
            Scene::Video => {
                let area = Rect {
                    width: width / 2,
                    height: height / 2,
                    ..window
                };
                self.draw(area, |x, y| movie(x, y, time));
                vec![area]
            }
            Scene::NewScreen => {
                self.draw(self.whole(), |x, y| page(time + 1, x, y));
                vec![self.whole()]
            }
        };
    }
}
