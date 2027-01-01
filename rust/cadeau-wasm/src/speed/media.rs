//! Measurements of what the modules add to WebM: other codecs, sound and images.

use core::time::Duration;

use super::{milliseconds, Measure, HEIGHT, ROUNDS_OF_CODECS, WIDTH};
use crate::pictures::Content;

#[cfg(all(feature = "encode", feature = "codecs"))]
const PICTURES: u32 = 10;

/// Times of several steps, each of them in rounds of the same length.
struct Times<const STEPS: usize> {
    clock: fn() -> Duration,
    rounds: Vec<[Vec<f64>; STEPS]>,
}

impl<const STEPS: usize> Times<STEPS> {
    fn new(clock: fn() -> Duration) -> Self {
        Self {
            clock,
            rounds: Vec::new(),
        }
    }

    fn start_round(&mut self) {
        self.rounds.push([(); STEPS].map(|()| Vec::new()));
    }

    /// Runs and measures a step in the current round.
    fn measure<T>(&mut self, step: usize, run: impl FnOnce() -> T) -> T {
        let start = (self.clock)();
        let result = run();
        let time = milliseconds((self.clock)().saturating_sub(start));
        if let Some(round) = self.rounds.last_mut() {
            round[step].push(time);
        }
        result
    }

    /// Returns the mean time of a step.
    fn finish(self, names: [String; STEPS]) -> Vec<Measure> {
        let mean = |times: &[f64]| times.iter().sum::<f64>() / times.len().max(1) as f64;
        let measure = |(step, name): (usize, String)| {
            let mut rounds: Vec<_> = self.rounds.iter().map(|round| mean(&round[step])).collect();
            let first = rounds[0];
            rounds.sort_by(f64::total_cmp);
            let mut best = self.rounds[0][step].clone();
            for round in &self.rounds {
                for (best, time) in best.iter_mut().zip(&round[step]) {
                    *best = best.min(*time);
                }
            }
            Measure {
                name,
                best: mean(&best),
                median: rounds[rounds.len() / 2],
                first,
            }
        };
        names.into_iter().enumerate().map(measure).collect()
    }
}

/// The names of the groups, for [`run`].
pub(super) fn groups() -> Vec<String> {
    let mut groups = Vec::new();
    for content in [Content::Desktop, Content::Film] {
        let name = content.name();
        if cfg!(all(feature = "encode", feature = "codecs")) {
            groups.extend(["av1", "h264"].map(|codec| format!("media {codec} {name}")));
        }
        if cfg!(feature = "images") {
            groups.extend(["webp", "webp-lossless", "jpeg", "avif"].map(|format| format!("image {format} {name}")));
        }
    }
    if cfg!(all(feature = "encode", feature = "codecs")) {
        groups.push("media opus sound".to_owned());
    }
    groups
}

/// Measures a group, or returns `None` if no group has these words.
#[allow(unused_variables)] // Without these features.
pub(super) fn run([kind, what, content]: [&str; 3], clock: fn() -> Duration) -> Option<Vec<Measure>> {
    let content = Content::ALL.into_iter().find(|other| other.name() == content);
    match (kind, what, content) {
        #[cfg(all(feature = "encode", feature = "codecs"))]
        ("media", "opus", None) => Some(measure_opus(clock)),
        #[cfg(all(feature = "encode", feature = "codecs"))]
        ("media", codec, Some(content)) => Some(measure_video(crate::video_codec(codec).ok()?, content, clock)),
        #[cfg(feature = "images")]
        ("image", format, Some(content)) => measure_image(format, content, clock),
        _ => None,
    }
}

fn picture(content: Content, time: usize) -> Vec<u8> {
    content.picture(WIDTH as usize, HEIGHT as usize, time)
}

#[cfg(all(feature = "encode", feature = "codecs"))]
fn measure_video(codec: xmf_media::VideoCodec, content: Content, clock: fn() -> Duration) -> Vec<Measure> {
    use crate::pixels::PixelFormat;
    use crate::{PictureDecoder, PictureEncoder, PictureEncoderOptions};

    let pictures: Vec<_> = (0..PICTURES).map(|time| picture(content, time as usize)).collect();
    let mut times = Times::<3>::new(clock);
    let mut bytes = 0;
    for _ in 0..ROUNDS_OF_CODECS {
        times.start_round();
        let options = PictureEncoderOptions::new(codec, WIDTH, HEIGHT);
        let mut encoder = PictureEncoder::new(&options).expect("the settings are valid");
        let mut player = PictureDecoder::new(codec, &[]).expect("the codec has a decoder");
        bytes = 0;
        for (picture, time) in pictures.iter().zip(0..) {
            let picture = picture.clone();
            let result = times.measure(0, || encoder.encode(picture, PixelFormat::Bgra, 40 * time, 40, false));
            let Some(packet) = result.expect("the picture is valid") else {
                continue;
            };
            bytes += packet.data.len();
            let time_ns = 40_000_000 * time.unsigned_abs();
            times.measure(1, || {
                player.decode(&packet.data, None, time_ns).expect("the data is valid");
            });
            while player.next_picture().is_some() {
                let pixels = times.measure(2, || player.pixels(PixelFormat::Rgba));
                assert!(pixels.is_ok());
            }
        }
    }
    let name = format!("{} {}, {bytes} bytes", crate::video_codec_name(codec), content.name());
    times.finish(["encode", "decode", "convert"].map(|step| format!("{step} {name}")))
}

/// Measures the time for a second of sound.
#[cfg(all(feature = "encode", feature = "codecs"))]
fn measure_opus(clock: fn() -> Duration) -> Vec<Measure> {
    use crate::{SoundDecoder, SoundEncoder};
    use xmf_media::AudioCodec;

    const SECONDS: u32 = 5;
    /// Highest value of the wave.
    const TOP: u32 = 200;
    // Two tones, made of integers.
    let sample = |at: u32| {
        let wave = |step: u32| {
            let position = at / 2 * step % (2 * TOP);
            position.min(2 * TOP - position)
        };
        (wave(3) + wave(7 + at % 2)) as f32 / (4 * TOP) as f32 - 0.25
    };
    let second: Vec<f32> = (0..2 * SoundEncoder::SAMPLE_RATE).map(sample).collect();
    let mut times = Times::<2>::new(clock);
    let mut bytes = 0;
    for _ in 0..ROUNDS_OF_CODECS {
        times.start_round();
        let mut encoder = SoundEncoder::new(2, None).expect("the settings are valid");
        let mut player = SoundDecoder::new(AudioCodec::Opus, &encoder.header(), 0).expect("the header is valid");
        bytes = 0;
        for number in 0..SECONDS {
            let packets = times
                .measure(0, || encoder.encode(&second))
                .expect("the sound is valid");
            times.measure(1, || {
                for (packet, i) in packets.iter().zip(0..) {
                    let time_ns = (u64::from(number) * 50 + i) * 20_000_000;
                    player.decode(packet, time_ns, 0).expect("the packet is valid");
                }
            });
            bytes += packets.iter().map(Vec::len).sum::<usize>();
        }
    }
    times.finish(["encode", "decode"].map(|step| format!("{step} opus, a second, {bytes} bytes")))
}

#[cfg(feature = "images")]
fn measure_image(format: &str, content: Content, clock: fn() -> Duration) -> Option<Vec<Measure>> {
    use xmf_image::{EncodeOptions, Image, ImageFormat, ImageView, LossyQuality, WebPCompression};

    let pixels = picture(content, 0);
    let image = ImageView::new(&pixels, WIDTH, HEIGHT, 4 * WIDTH).expect("the size is right");
    let mut options = EncodeOptions::default();
    let file_format = match format {
        "webp" => {
            options.webp_compression = WebPCompression::Lossy(LossyQuality::new(90)?);
            ImageFormat::WebP
        }
        "webp-lossless" => ImageFormat::WebP,
        "jpeg" => ImageFormat::Jpeg,
        "avif" => ImageFormat::Avif,
        _ => return None,
    };
    let mut times = Times::<2>::new(clock);
    let mut bytes = 0;
    for _ in 0..ROUNDS_OF_CODECS {
        times.start_round();
        let file = times
            .measure(0, || image.encode_with(file_format, &options))
            .expect("the image is valid");
        bytes = file.len();
        times
            .measure(1, || Image::decode(&file, file_format))
            .expect("the file is valid");
    }
    let name = format!("{format} {}, {bytes} bytes", content.name());
    Some(times.finish(["encode", "decode"].map(|step| format!("{step} {name}"))))
}
