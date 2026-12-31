//! Makes settings and sequences of pictures from a seed.
//!
//! `tests/data/encoded.md5` depends on every number that is drawn here.

use std::time::Duration;

use xmf_vp8::{
    EncodeError, EncoderConfig, FrameFlags, Image, ImagePlane, RateControlMode, References, ScreenContent, Speed,
    Timebase,
};

/// Number of sequences in `tests/data/encoded.md5`.
pub(crate) const SEQUENCES: u64 = 97;

/// A xorshift generator.
struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self {
        // Close seeds must not give similar numbers.
        Self((seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// A number below `end`.
    fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        u32::try_from((self.0 >> 8) % u64::from(end)).expect("below a u32")
    }

    fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).expect("below 256")
    }

    /// True one time in `count`.
    fn one_in(&mut self, count: u32) -> bool {
        self.below(count) == 0
    }

    fn pick<T: Copy>(&mut self, values: &[T]) -> T {
        values[usize::try_from(self.below(u32::try_from(values.len()).expect("few values"))).expect("below a usize")]
    }
}

/// Picture without padding.
#[derive(Clone)]
pub(crate) struct Picture {
    pub(crate) width: usize,
    pub(crate) height: usize,
    /// Y, U and V.
    pub(crate) planes: [Vec<u8>; 3],
}

impl Picture {
    fn new(width: usize, height: usize, [y, u, v]: [u8; 3]) -> Self {
        let chroma = width.div_ceil(2) * height.div_ceil(2);
        Self {
            width,
            height,
            planes: [vec![y; width * height], vec![u; chroma], vec![v; chroma]],
        }
    }

    fn plane_width(&self, p: usize) -> usize {
        if p == 0 {
            self.width
        } else {
            self.width.div_ceil(2)
        }
    }

    pub(crate) fn as_image(&self) -> Result<Image<'_>, EncodeError> {
        let plane = |p: usize| ImagePlane {
            data: &self.planes[p],
            stride: self.plane_width(p),
        };
        let size = |size: usize| u32::try_from(size).expect("small picture");
        Image::new(size(self.width), size(self.height), [plane(0), plane(1), plane(2)])
    }

    /// Changes each sample from the plane, the position in the plane and the old picture.
    fn update(&mut self, sample: impl Fn(&Self, usize, usize, usize) -> u8) {
        let old = self.clone();
        for (p, plane) in self.planes.iter_mut().enumerate() {
            let width = old.plane_width(p);
            for (i, value) in plane.iter_mut().enumerate() {
                *value = sample(&old, p, i % width, i / width);
            }
        }
    }

    /// Moves the picture, around the edges.
    fn scroll(&mut self, dx: usize, dy: usize) {
        self.update(|old, p, x, y| {
            let width = old.plane_width(p);
            let height = old.planes[p].len() / width;
            let (dx, dy) = if p == 0 { (dx, dy) } else { (dx / 2, dy / 2) };
            old.planes[p][(y + dy) % height * width + (x + dx) % width]
        });
    }

    fn fill(&mut self, (left, top): (usize, usize), (width, height): (usize, usize), color: [u8; 3]) {
        self.update(|old, p, x, y| {
            let (luma_x, luma_y) = if p == 0 { (x, y) } else { (x * 2, y * 2) };
            let is_inside = (left..left + width).contains(&luma_x) && (top..top + height).contains(&luma_y);
            if is_inside {
                color[p]
            } else {
                old.planes[p][y * old.plane_width(p) + x]
            }
        });
    }

    /// Draws something that looks like a character.
    fn draw_glyph(&mut self, random: &mut Random) {
        let (left, top) = self.position(random);
        let ink = random.pick(&[16, 16, 60, 200]);
        for y in top..(top + 8).min(self.height) {
            for x in left..(left + 8).min(self.width) {
                if random.one_in(2) {
                    self.planes[0][y * self.width + x] = ink;
                }
            }
        }
    }

    fn position(&self, random: &mut Random) -> (usize, usize) {
        let mut below =
            |size: usize| usize::try_from(random.below(u32::try_from(size).expect("small"))).expect("small");
        (below(self.width), below(self.height))
    }
}

#[derive(Clone, Copy)]
enum Scene {
    /// Characters, rectangles and scrolling.
    Screen,
    /// Smooth shapes that move by less than a pixel.
    Waves,
    Noise,
    /// Blocks with colors close to those of skin.
    Skin,
    /// Patterns of the lowest and highest samples, which give the largest coefficients.
    Contrast,
}

impl Scene {
    fn first_picture(self, width: usize, height: usize, random: &mut Random) -> Picture {
        let mut picture = Picture::new(width, height, [235, 128, 128]);
        match self {
            Scene::Screen => (0..=width * height / 300).for_each(|_| picture.draw_glyph(random)),
            Scene::Waves => draw_waves(&mut picture, 0),
            Scene::Noise => picture
                .planes
                .iter_mut()
                .flatten()
                .for_each(|sample| *sample = random.byte()),
            Scene::Skin => draw_skin(&mut picture, random),
            Scene::Contrast => draw_contrast(&mut picture, random, 1),
        }
        picture
    }

    fn update(self, picture: &mut Picture, tick: usize, random: &mut Random) {
        match self {
            Scene::Screen => match random.below(5) {
                0 | 1 => (0..random.below(12)).for_each(|_| picture.draw_glyph(random)),
                2 => {
                    let (corner, size) = (picture.position(random), picture.position(random));
                    let color = [random.byte(), random.byte(), random.byte()];
                    picture.fill(corner, size, color);
                }
                3 => {
                    let rows = usize::try_from(random.below(16)).expect("small");
                    picture.scroll(0, rows);
                }
                _ => {
                    let (dx, dy) = (random.below(5), random.below(5));
                    picture.scroll(usize::try_from(dx).expect("small"), usize::try_from(dy).expect("small"));
                }
            },
            Scene::Waves => draw_waves(picture, tick),
            Scene::Noise => {
                for sample in picture.planes.iter_mut().flatten() {
                    *sample = sample.wrapping_add(random.byte() & 7).wrapping_sub(3);
                }
            }
            Scene::Skin => {
                if random.one_in(6) {
                    draw_skin(picture, random);
                }
                picture.draw_glyph(random);
            }
            Scene::Contrast => match random.below(4) {
                0 => picture.update(|old, p, x, y| 255 - old.planes[p][y * old.plane_width(p) + x]),
                1 => picture.scroll(1, 1),
                _ => draw_contrast(picture, random, 3),
            },
        }
    }
}

/// Height of a wave between 0 and 100. It is made of parabolas, to have no floating point numbers.
fn wave(position: usize) -> usize {
    let x = position % 64;
    let half = x % 32;
    let arch = half * (32 - half) * 50 / 256;
    if x < 32 {
        50 + arch
    } else {
        50 - arch
    }
}

fn draw_waves(picture: &mut Picture, tick: usize) {
    picture.update(|_, p, x, y| {
        let scale = if p == 0 { 3 } else { 6 };
        let height = 20 + wave(x * scale + tick * 4) + wave(y * (scale + 1) + 640 - tick % 640);
        u8::try_from(height).expect("below 256")
    });
}

fn draw_skin(picture: &mut Picture, random: &mut Random) {
    for y in (0..picture.height).step_by(16) {
        for x in (0..picture.width).step_by(16) {
            let color = if random.one_in(8) {
                [120, 128, 128]
            } else {
                let mut near = |value: u8| value + random.byte() % 10;
                [near(100), near(104), near(145)]
            };
            picture.fill((x, y), (16, 16), color);
        }
    }
}

/// Draws a pattern of 0 and 255 in one macroblock out of `period`.
fn draw_contrast(picture: &mut Picture, random: &mut Random, period: u32) {
    let (cols, rows) = (picture.width.div_ceil(16), picture.height.div_ceil(16));
    // For each macroblock and plane, the 64 samples that repeat. `None` keeps the old samples.
    let patterns: Vec<Option<[u64; 3]>> = (0..cols * rows)
        .map(|_| {
            let mut pattern = || match random.below(6) {
                0 => 0x55aa_55aa_55aa_55aa, // Squares of one sample.
                1 => 0x3333_cccc_3333_cccc, // Squares of two samples.
                2 => 0x0f0f_0f0f_f0f0_f0f0,
                3 => 0x5555_5555_5555_5555,
                4 => 0,
                _ => u64::from_le_bytes([(); 8].map(|()| random.byte())),
            };
            let patterns = [pattern(), pattern(), pattern()];
            random.one_in(period).then_some(patterns)
        })
        .collect();
    picture.update(|old, p, x, y| {
        let mb_size = if p == 0 { 16 } else { 8 };
        match patterns[y / mb_size * cols + x / mb_size] {
            Some(patterns) if patterns[p] >> (y % 8 * 8 + x % 8) & 1 == 1 => 255,
            Some(_) => 0,
            None => old.planes[p][y * old.plane_width(p) + x],
        }
    });
}

/// A picture to encode.
pub(crate) struct Step {
    pub(crate) picture: Picture,
    pub(crate) timestamp: i64,
    pub(crate) duration: u64,
    pub(crate) flags: FrameFlags,
    /// How long the encoder believes that it needs for the picture.
    pub(crate) encoding_time: Duration,
}

pub(crate) struct Sequence {
    pub(crate) config: EncoderConfig,
    pub(crate) steps: Vec<Step>,
}

impl Sequence {
    pub(crate) fn new(seed: u64) -> Self {
        Self::with_size(seed, None)
    }

    /// `size` replaces the one that the seed gives.
    pub(crate) fn with_size(seed: u64, size: Option<(u32, u32)>) -> Self {
        let mut random = Random::new(seed);
        // Each speed comes with each scene, and one sequence in four has an automatic speed.
        let index = u32::try_from(seed).expect("small seed");
        let encoder_speed = if index % 4 == 3 {
            Speed::Automatic(random.pick(&[0, 0, 6, 8, 12]))
        } else {
            Speed::Fixed(u8::try_from(4 + index % 13).expect("at most 16"))
        };
        let is_contrast = (68..92).contains(&index);
        let scene = if is_contrast {
            Scene::Contrast
        } else {
            [Scene::Screen, Scene::Screen, Scene::Waves, Scene::Noise, Scene::Skin]
                [usize::try_from(index % 5).expect("below 5")]
        };
        // A static screen, where the encoder improves the quality little by little until nothing is left to do.
        let is_long = index % 16 == 5 && !is_contrast || (64..68).contains(&index);

        // Bitrates where values of the rate control of libvpx overflow. The frames must be large, because the bitrate is
        // limited to that of uncompressed frames.
        let extreme = match index {
            92 => Some((640, 400, RateControlMode::Cbr, 600_000)),
            93 => Some((1280, 720, RateControlMode::Cbr, 4_000_000)),
            94 => Some((400, 300, RateControlMode::Vbr, 40_000)),
            95 => Some((960, 560, RateControlMode::Vbr, 4_000_000)),
            96 => Some((1000, 700, RateControlMode::Cbr, 2_900_000)),
            _ => None,
        };

        let (width, height) = match index % 8 {
            _ if extreme.is_some() => extreme.map(|(width, height, ..)| (width, height)).expect("checked"),
            0 if index < 64 => (1 + random.below(18), 1 + random.below(18)),
            1 if index < 64 => (353, 290),
            _ => (16 + random.below(80), 16 + random.below(80)),
        };
        let (width, height) = size.unwrap_or((width, height));
        let mut config = EncoderConfig::new(width, height);
        config.timebase = random
            .pick(&[(1, 1000), (1, 1000), (1, 30), (1, 90000)])
            .into_timebase();
        config.speed = encoder_speed;
        config.bitrate = random.pick(&[1, 20, 100, 400, 1000, 5000]);
        if random.one_in(3) {
            config.min_quantizer = u8::try_from(random.below(40)).expect("below 256");
            config.max_quantizer = config.min_quantizer + u8::try_from(random.below(24)).expect("below 256");
        }
        if random.one_in(6) {
            config.static_threshold = random.pick(&[100, 1000, 50000]);
        }
        // The other mode is that of the recorder.
        if !random.one_in(3) {
            config.rate_control = RateControlMode::Cbr;
            config.max_key_frame_interval = 9999;
            (config.drop_frame_threshold, config.screen_content) = random.pick(&[
                (0, ScreenContent::On),
                (5, ScreenContent::On),
                (10, ScreenContent::LimitOvershoot),
                (60, ScreenContent::Off),
            ]);
        }
        // The durations of these sequences make the frame rate that libvpx computes infinite at the end. This only matters
        // when it drops a frame that is too large, after a long time without changes.
        let has_infinite_rate = (64..68).contains(&index);
        if has_infinite_rate {
            config.timebase = (1, 1000).into_timebase();
            config.rate_control = RateControlMode::Cbr;
            config.max_key_frame_interval = 9999;
            (config.drop_frame_threshold, config.screen_content) = (5, ScreenContent::On);
        }
        if is_long {
            (config.bitrate, config.min_quantizer, config.max_quantizer) = (5000, 0, 40);
        }

        if is_contrast {
            // Coarse quantizers, where the reconstructed samples go the farthest out of range.
            config.min_quantizer = u8::try_from(50 + random.below(14)).expect("below 256");
            config.max_quantizer = 63;
        }

        if let Some((_, _, rate_control, bitrate)) = extreme {
            config.timebase = (1, 180).into_timebase();
            (config.rate_control, config.bitrate) = (rate_control, bitrate);
            (config.min_quantizer, config.max_quantizer) = (4, 63);
            if index == 96 {
                (config.drop_frame_threshold, config.screen_content) = (10, ScreenContent::LimitOvershoot);
            } else {
                (config.drop_frame_threshold, config.screen_content) = (0, ScreenContent::Off);
            }
        }

        let count = match () {
            () if is_long => 300,
            () if width > 200 => 6,
            () => 30,
        };
        let has_flags = random.one_in(4) || is_contrast;
        let ticks_per_second = config.timebase.denominator;
        let mut picture = scene.first_picture(
            usize::try_from(width).expect("small"),
            usize::try_from(height).expect("small"),
            &mut random,
        );
        let mut timestamp = i64::from(random.below(1000));
        let steps = (0..count)
            .map(|tick| {
                let is_static = is_long && tick > 10 || random.one_in(5);
                if tick > 0 && !is_static {
                    scene.update(&mut picture, tick, &mut random);
                }
                if has_infinite_rate && tick == 280 {
                    picture = Scene::Noise.first_picture(picture.width, picture.height, &mut random);
                }
                let mut duration = (ticks_per_second / random.pick(&[10, 10, 10, 10, 30, 4])).max(1);
                let mut flags = flags(&mut random, has_flags && !is_long);
                let mut pause = 0;
                let encoding_time = Duration::from_micros(random.pick(&[100, 5000, 40_000, 400_000]));
                if random.one_in(10) {
                    pause = ticks_per_second;
                }
                if has_infinite_rate {
                    (duration, pause) = (if tick < 270 { 10_500 } else { 9500 }, 0);
                    flags.force_key_frame = false;
                }
                if index == 96 {
                    // Two frames per second, so that each one receives many bits.
                    (duration, pause) = (90, 0);
                }
                let step = Step {
                    picture: picture.clone(),
                    timestamp,
                    duration: duration.into(),
                    flags,
                    encoding_time,
                };
                timestamp += i64::from(duration + pause);
                step
            })
            .collect();
        Self { config, steps }
    }
}

trait IntoTimebase {
    fn into_timebase(self) -> Timebase;
}

impl IntoTimebase for (u32, u32) {
    fn into_timebase(self) -> Timebase {
        Timebase {
            numerator: self.0,
            denominator: self.1,
        }
    }
}

fn flags(random: &mut Random, has_references: bool) -> FrameFlags {
    let mut flags = FrameFlags::default();
    flags.force_key_frame = random.one_in(40);
    if has_references && random.one_in(3) {
        let mut references = || References {
            last: random.one_in(4),
            golden: random.one_in(4),
            alt_ref: random.one_in(4),
        };
        (flags.unused_references, flags.kept_references) = (references(), references());
        flags.update_golden = !flags.kept_references.golden && random.one_in(3);
        flags.update_alt_ref = !flags.kept_references.alt_ref && random.one_in(3);
    }
    flags
}
