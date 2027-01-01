//! Measurements on made-up pictures. The native program `examples/speed.rs` and the page run the same code.

#[cfg(any(all(feature = "encode", feature = "codecs"), feature = "images"))]
mod media;

use core::time::Duration;

use xmf_xpp::Size;

use crate::checks::Functions;
use crate::pictures::Content;
use crate::pixels::{PixelFormat, YuvPicture};
use crate::{default_bitrate, Codec};

/// Shortest time of a round for the functions on pixels. The clock of a page can have steps of 0.1 ms.
const ROUND: Duration = Duration::from_millis(10);

const ROUNDS_OF_FUNCTIONS: usize = 11;
const ROUNDS_OF_CODECS: usize = 3;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const PICTURES: usize = 20;

/// Times for one call or one picture, in milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Measure {
    pub name: String,
    /// Best of all rounds. For codecs, mean of the best time of each picture.
    pub best: f64,
    /// Median of the rounds.
    pub median: f64,
    /// The first round, which includes the compilation in a browser.
    pub first: f64,
}

/// The names of the groups of measurements, for [`run`].
pub fn groups() -> Vec<String> {
    let sizes = [(64, 64), (640, 360), (1280, 720), (3840, 2160)];
    let mut groups: Vec<_> = sizes
        .iter()
        .map(|(width, height)| format!("pixels {width}x{height}"))
        .collect();
    for content in [Content::Desktop, Content::Film] {
        for (codec, speeds) in [("vp8", &["auto", "4", "8"][..]), ("vp9", &["4", "6", "9"])] {
            for speed in speeds {
                groups.push(format!("{codec} {speed} {}", content.name()));
            }
        }
    }
    #[cfg(any(all(feature = "encode", feature = "codecs"), feature = "images"))]
    groups.extend(media::groups());
    groups
}

/// Measures a group. `clock` returns the time since any fixed instant. A name that does not exist gives nothing.
pub fn run(group: &str, clock: fn() -> Duration) -> Vec<Measure> {
    let mut words = group.split(' ');
    match (words.next(), words.next(), words.next()) {
        (Some("pixels"), Some(size), None) => {
            let size = size
                .split_once('x')
                .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)));
            match size {
                Some((width, height)) => measure_pixels(Size { width, height }, clock),
                None => Vec::new(),
            }
        }
        (Some(codec), Some(speed), Some(content)) => {
            let codec = match codec {
                "vp8" => Codec::Vp8,
                "vp9" => Codec::Vp9,
                #[cfg(any(all(feature = "encode", feature = "codecs"), feature = "images"))]
                kind => return media::run([kind, speed, content], clock).unwrap_or_default(),
                #[cfg(not(any(all(feature = "encode", feature = "codecs"), feature = "images")))]
                _ => return Vec::new(),
            };
            match Content::ALL.into_iter().find(|other| other.name() == content) {
                Some(content) => measure_codec(group, codec, speed.parse().ok(), content, clock),
                None => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

fn milliseconds(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

fn measure_pixels(size: Size, clock: fn() -> Duration) -> Vec<Measure> {
    let mut functions = Functions::new(size, Content::Desktop.picture(size.width, size.height, 0));
    let mut measure = |name: &&str| {
        let mut time = |count: u32| {
            let start = clock();
            for _ in 0..count {
                functions.run(name);
            }
            clock().saturating_sub(start)
        };
        let first = milliseconds(time(1));
        let mut count = 1;
        while time(count) < ROUND {
            count *= 2;
        }
        let mut rounds = [0; ROUNDS_OF_FUNCTIONS].map(|_| milliseconds(time(count)) / f64::from(count));
        rounds.sort_by(f64::total_cmp);
        Measure {
            name: format!("{name} {}x{}", size.width, size.height),
            best: rounds[0],
            median: rounds[ROUNDS_OF_FUNCTIONS / 2],
            first,
        }
    };
    Functions::NAMES.iter().map(&mut measure).collect()
}

fn measure_codec(
    group: &str,
    codec: Codec,
    speed: Option<u8>,
    content: Content,
    clock: fn() -> Duration,
) -> Vec<Measure> {
    let (width, height) = (WIDTH, HEIGHT);
    let pictures: Vec<_> = (0..PICTURES)
        .map(|time| {
            let mut picture = YuvPicture::new(width, height).expect("the picture is small");
            let pixels = content.picture(WIDTH as usize, HEIGHT as usize, time);
            picture.set(&pixels, PixelFormat::Bgra).expect("the size is right");
            picture
        })
        .collect();

    // Encoding and decoding times of each picture in each round.
    let mut times = [0; ROUNDS_OF_CODECS].map(|_| [[0.0; PICTURES]; 2]);
    let mut bytes = 0;
    macro_rules! measure {
        ($codec:ident, $config:expr, $encoder:expr) => {
            for round in &mut times {
                let mut config = $codec::EncoderConfig::new(width, height);
                config.bitrate = default_bitrate(width, height);
                $config(&mut config);
                let mut encoder = $encoder(config).expect("the settings are valid");
                let mut decoder = $codec::Decoder::new($codec::DecoderConfig::default());
                bytes = 0;
                for ((i, picture), time) in pictures.iter().enumerate().zip(0..) {
                    let planes = picture
                        .planes()
                        .map(|(data, stride)| $codec::ImagePlane { data, stride });
                    let image = $codec::Image::new(width, height, planes).expect("the planes are complete");
                    let start = clock();
                    let packet = encoder.encode(&image, time, 1, $codec::FrameFlags::default());
                    let end = clock();
                    round[0][i] = milliseconds(end.saturating_sub(start));
                    if let Some(packet) = packet.expect("the picture is valid") {
                        bytes += packet.data.len();
                        let start = clock();
                        decoder.decode(packet.data).expect("the packet is valid");
                        round[1][i] = milliseconds(clock().saturating_sub(start));
                    }
                }
            }
        };
    }
    match codec {
        Codec::Vp8 => measure!(
            xmf_vp8,
            |config: &mut xmf_vp8::EncoderConfig| {
                if let Some(speed) = speed {
                    config.speed = xmf_vp8::Speed::Fixed(speed);
                }
            },
            |config| xmf_vp8::Encoder::with_clock(config, clock)
        ),
        Codec::Vp9 => measure!(
            xmf_vp9,
            |config: &mut xmf_vp9::EncoderConfig| {
                config.speed = match speed {
                    Some(6) => xmf_vp9::Speed::Six,
                    Some(9) => xmf_vp9::Speed::Nine,
                    _ => xmf_vp9::Speed::Four,
                }
            },
            xmf_vp9::Encoder::new
        ),
    }

    let count = PICTURES as f64;
    let measure = |part: usize, name: &str| {
        let mean = |times: &[f64; PICTURES]| times.iter().sum::<f64>() / count;
        let mut rounds = times.map(|round| mean(&round[part]));
        let first = rounds[0];
        rounds.sort_by(f64::total_cmp);
        let mut best = [f64::MAX; PICTURES];
        for round in &times {
            for (best, time) in best.iter_mut().zip(round[part]) {
                *best = best.min(time);
            }
        }
        Measure {
            name: format!("{name} {group}, {bytes} bytes"),
            best: mean(&best),
            median: rounds[ROUNDS_OF_CODECS / 2],
            first,
        }
    };
    vec![measure(0, "encode"), measure(1, "decode")]
}
