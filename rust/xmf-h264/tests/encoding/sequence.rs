//! Pictures for the tests.

// Not every test needs everything, and the numbers are small.
#![allow(
    dead_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

/// What the pictures show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scene {
    /// Windows with text: the text scrolls, a window moves, and another scene comes sometimes.
    Desktop,
    /// Smooth shapes that move by fractions of a sample, with some noise.
    Movie,
    /// Only noise.
    Noise,
    /// The same picture, except for a small area that blinks.
    Still,
}

pub(crate) const SCENES: [Scene; 4] = [Scene::Desktop, Scene::Movie, Scene::Noise, Scene::Still];

/// Planes of a picture, without padding.
#[derive(Debug, Clone)]
pub(crate) struct Planes {
    pub(crate) index: usize,
    pub(crate) luma: Vec<u8>,
    pub(crate) chroma: [Vec<u8>; 2],
}

impl Planes {
    /// Time of the picture, in milliseconds.
    pub(crate) fn time(&self, frame_rate: f32) -> i64 {
        (self.index as f64 * 1000.0 / f64::from(frame_rate)) as i64
    }
}

fn hash(values: [i32; 3]) -> u32 {
    let mut state = 0x9E37_79B9u32;
    for value in values {
        state = (state ^ value as u32).wrapping_mul(0x85EB_CA6B);
        state ^= state >> 13;
    }
    state.wrapping_mul(0xC2B2_AE35) ^ (state >> 16)
}

/// Color of a position of the desktop: Y, U and V.
fn desktop(x: i32, y: i32, time: i32, width: i32, height: i32) -> [u8; 3] {
    let scene = time / 23;
    // A small window that moves over the others.
    let (window_x, window_y) = (width / 8 + time % 23 * 6, height / 3 + time % 23 * 2);
    if (0..width / 4).contains(&(x - window_x)) && (0..height / 4).contains(&(y - window_y)) {
        return if y - window_y < 12 {
            [90, 170, 110]
        } else {
            [235, 128, 128]
        };
    }
    // Text on the left, which scrolls from time to time. The right does not move.
    let scroll = if x < width * 2 / 3 { time / 2 * 9 } else { 0 };
    let (column, line) = (x / 7, (y + scroll) / 14);
    let (in_x, in_y) = (x % 7, (y + scroll) % 14);
    let letter = hash([column, line, scene / 2]);
    let is_ink = letter % 5 != 0
        && line % 6 != 0
        && (2..11).contains(&in_y)
        && in_x < 6
        && hash([letter as i32, in_x / 2, in_y / 2]) % 2 == 0;
    match (is_ink, scene % 2 == 0) {
        (true, true) => [30, 128, 128],
        (true, false) => [200, 100, 160],
        (false, true) => [250, 128, 128],
        (false, false) => [(40 + x * 30 / width) as u8, 140, 120],
    }
}

fn movie(x: i32, y: i32, time: i32) -> [u8; 3] {
    // Close to a sine, but the same on every computer.
    let wave = |angle: f64| {
        let turns = angle / std::f64::consts::TAU;
        let t = 2.0 * (turns - turns.floor()) - 1.0;
        -4.0 * t * (1.0 - t.abs())
    };
    let (x, y, t) = (
        f64::from(x) + f64::from(time) * 1.3,
        f64::from(y) - f64::from(time) * 0.7,
        time,
    );
    let shape = wave(x / 11.0) * wave(y / 17.0) * 60.0 + wave((x + y) / 5.0) * 18.0 + wave(x / 70.0) * 30.0;
    let noise = f64::from(hash([x as i32, y as i32, t]) % 5);
    [
        (128.0 + shape + noise) as u8,
        (128.0 + wave(x / 40.0) * 30.0) as u8,
        (128.0 + wave(y / 30.0) * 40.0) as u8,
    ]
}

/// Makes the picture number `time`.
pub(crate) fn picture(scene: Scene, [width, height]: [usize; 2], time: usize) -> Planes {
    let (w, h, time) = (width as i32, height as i32, time as i32);
    let color = |x: usize, y: usize| {
        let (x, y) = (x as i32, y as i32);
        match scene {
            Scene::Desktop => desktop(x, y, time, w, h),
            Scene::Movie => movie(x, y, time),
            Scene::Noise => hash([x, y, time]).to_le_bytes()[..3].try_into().expect("three bytes"),
            Scene::Still if x < 20 && y < 20 => [if time % 4 < 2 { 20 } else { 220 }, 128, 128],
            Scene::Still => desktop(x, y, 0, w, h),
        }
    };
    let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
    let plane = |i: usize| {
        (0..chroma_width * chroma_height)
            .map(|at| color(at % chroma_width * 2, at / chroma_width * 2)[i])
            .collect()
    };
    Planes {
        index: time as usize,
        luma: (0..width * height).map(|at| color(at % width, at / width)[0]).collect(),
        chroma: [plane(1), plane(2)],
    }
}
