//! Measures the server and the client with what users do on a remote desktop.
//!
//! `rdp_speed [WIDTHxHEIGHT] [FRAMES] [THREADS] [bitrate BITS_PER_SECOND]`

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::print_stdout,
    clippy::unwrap_used
)]

use std::time::{Duration, Instant};

use xmf_color as _;
use xmf_h264 as _;
use xmf_rdp::{AuxiliaryView, Client, Codec, Quality, Rect, Server, ServerConfig, Source, Surface};

const PIXEL: usize = 4;
const LETTER: [usize; 2] = [8, 18];

#[derive(Debug, Clone, Copy)]
enum Scene {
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

const SCENES: [Scene; 5] = [
    Scene::Typing,
    Scene::Scrolling,
    Scene::MovingWindow,
    Scene::Video,
    Scene::NewScreen,
];

fn hash(values: [usize; 3]) -> usize {
    let mut state = 0x9E37_79B9u32;
    for value in values {
        state = (state ^ value as u32).wrapping_mul(0x85EB_CA6B);
        state ^= state >> 13;
    }
    (state.wrapping_mul(0xC2B2_AE35) ^ (state >> 16)) as usize
}

/// How dark one third of a pixel of a letter is, from 0 to 2.
fn ink(letter: usize, x: usize, y: usize) -> usize {
    if !(3..14).contains(&y) || x >= 3 * 7 {
        return 0;
    }
    let is_stroke = |x: usize| hash([letter, x / 4, y / 3]) % 3 == 0;
    usize::from(is_stroke(x)) + usize::from(is_stroke(x + 1))
}

/// A page of text, whose edges have colors as with ClearType.
fn page(text: usize, x: usize, y: usize) -> [u8; 3] {
    let (column, line) = (x / LETTER[0], y / LETTER[1]);
    let word = hash([text, column / 6, line]);
    if line % 7 == 6 || column % 6 == 5 || word % 5 == 0 {
        return [255; 3];
    }
    let color = [[30, 30, 30], [200, 80, 0], [40, 40, 200]][[0, 0, 0, 0, 1, 2][word % 6]];
    let letter = hash([text, column, line]) % 60;
    // Blue is the last third of a pixel.
    let mut channel = 3;
    color.map(|color: usize| {
        channel -= 1;
        let dark = ink(letter, 3 * (x % LETTER[0]) + channel, y % LETTER[1]);
        ((255 * (2 - dark) + color * dark) / 2) as u8
    })
}

fn movie(x: usize, y: usize, time: usize) -> [u8; 3] {
    let wave = |value: f32| (value.sin() + 1.0) * 100.0;
    let noise = (hash([x, y, time]) % 7) as f32;
    let (x, y, time) = (x as f32, y as f32, time as f32);
    [
        wave(x / 40.0 + time / 9.0) * 0.6 + wave(y / 17.0) * 0.4 + noise,
        wave(y / 60.0 - time / 14.0) + noise,
        wave((x + y) / 90.0 + time / 20.0) + noise,
    ]
    .map(|value| value as u8)
}

struct Desktop {
    scene: Scene,
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Desktop {
    fn new(scene: Scene, width: usize, height: usize) -> Self {
        let mut desktop = Self {
            scene,
            width,
            height,
            data: vec![0; width * height * PIXEL],
        };
        desktop.draw(desktop.whole(), |x, y| page(0, x, y));
        desktop
    }

    fn whole(&self) -> Rect {
        let (width, height) = (self.width, self.height);
        Rect {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    fn draw(&mut self, area: Rect, color: impl Fn(usize, usize) -> [u8; 3]) {
        let rows = self.data.chunks_exact_mut(self.width * PIXEL).enumerate();
        for (y, row) in rows.skip(area.y).take(area.height) {
            let pixels = row.chunks_exact_mut(PIXEL).enumerate();
            for (x, pixel) in pixels.skip(area.x).take(area.width) {
                pixel[..3].copy_from_slice(&color(x, y));
            }
        }
    }

    /// Draws the next frame, and returns what changed.
    fn step(&mut self, time: usize) -> Vec<Rect> {
        let (width, height) = (self.width, self.height);
        let window = Rect {
            x: width / 8,
            y: height / 8,
            width: width / 2,
            height: height * 5 / 8,
        };
        match self.scene {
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
                vec![window]
            }
            Scene::MovingWindow => {
                let position = |time: usize| Rect {
                    x: 7 * time % (width / 2),
                    y: 3 * time % (height / 4),
                    ..window
                };
                let (from, to) = (position(time.saturating_sub(1)), position(time));
                self.draw(from, |x, y| page(0, x, y));
                self.draw(to, |x, y| page(1, x - to.x, y - to.y));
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
        }
    }
}

/// Peak signal-to-noise ratio of B, G and R, in decibels.
fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let pixels = a.chunks_exact(PIXEL).zip(b.chunks_exact(PIXEL));
    let errors: u64 = pixels
        .flat_map(|(a, b)| a.iter().zip(b).take(3))
        .map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2))
        .sum();
    let mean = errors as f64 / (a.len() / PIXEL * 3) as f64;
    10.0 * (255.0f64.powi(2) / mean.max(1e-9)).log10()
}

/// Median and 95th percentile, in milliseconds.
fn times(mut times: Vec<Duration>) -> [f64; 2] {
    times.sort();
    [50, 95].map(|percent| times[(times.len() - 1) * percent / 100].as_secs_f64() * 1000.0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |i: usize, default: usize| args.get(i).map_or(default, |arg| arg.parse().unwrap());
    let size = args.first().map_or("1920x1080", |size| size);
    let (width, height) = size.split_once('x').unwrap();
    let (width, height): (usize, usize) = (width.parse().unwrap(), height.parse().unwrap());
    let (frames, threads) = (number(1, 60), number(2, 1));
    let quality = match args.get(3).map(String::as_str) {
        Some("bitrate") => Quality::Bitrate(number(4, 0) as u32),
        _ => Quality::Quantizer(24),
    };

    println!("{width}x{height}, {frames} frames, {threads} thread(s), {quality:?}");
    println!("scene         codec                 encode ms       decode ms      kB/frame  left out  PSNR");
    println!("                                    median   95%    median   95%");
    let modes = [
        (Codec::Avc420, AuxiliaryView::Together, "AVC420"),
        (Codec::Avc444, AuxiliaryView::Together, "AVC444"),
        (Codec::Avc444V2, AuxiliaryView::Together, "AVC444v2"),
        (Codec::Avc444V2, AuxiliaryView::WhenStill, "AVC444v2, late"),
    ];
    for scene in SCENES {
        for (codec, auxiliary_view, name) in modes {
            let mut config = ServerConfig::new(width, height, codec);
            config.quality = quality;
            config.auxiliary_view = auxiliary_view;
            config.threads = threads as u32;
            let mut server = Server::new(config).unwrap();
            let mut client = Client::default();
            let mut desktop = Desktop::new(scene, width, height);
            let mut screen = vec![0; desktop.data.len()];
            let (mut encoding, mut decoding) = (Vec::new(), Vec::new());
            let (mut bytes, mut left_out) = (0, 0);
            for time in 0..=frames {
                // The first frame is the start of the session, which is not in the results.
                let changed = if time == 0 { Vec::new() } else { desktop.step(time) };
                let source = Source {
                    data: &desktop.data,
                    stride: width * PIXEL,
                    width,
                    height,
                };
                let start = Instant::now();
                let message = server.encode(source, &changed, time as i64 * 33).unwrap();
                let encoded = start.elapsed();
                let len = message.map_or(0, |message| message.data.len());
                let start = Instant::now();
                if let Some(message) = message {
                    let surface = Surface {
                        data: &mut screen,
                        stride: width * PIXEL,
                        width,
                        height,
                    };
                    client.decode(codec, message.data, surface).unwrap();
                }
                if time > 0 {
                    encoding.push(encoded);
                    decoding.push(start.elapsed());
                    bytes += len;
                    left_out += usize::from(message.is_none());
                }
            }
            let ([encode, encode_95], [decode, decode_95]) = (times(encoding), times(decoding));
            println!(
                "{:<13} {name:<20} {encode:>7.2} {encode_95:>7.2} {decode:>7.2} {decode_95:>7.2} {:>10.1} {left_out:>7} {:>8.2}",
                format!("{scene:?}"),
                bytes as f64 / frames as f64 / 1000.0,
                psnr(&desktop.data, &screen),
            );
        }
    }
}
