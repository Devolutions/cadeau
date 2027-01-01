//! The encoder of H.264, with any settings, images and times.

use std::ops::RangeInclusive;

use xmf_h264::{
    ColorDescription, Complexity, ConfigError, Content, Decoder, EncodeError, Encoder, EncoderConfig, EntropyCoding,
    Frame, FrameFlags, Image, ImagePlane, RateControl,
};

use crate::input::{Input, Packets};
use crate::Random;

/// Largest frame of the levels, in macroblocks. Larger ones must be refused.
const MAX_MACROBLOCKS: u64 = 36_864;
/// Largest frame to encode here, in pixels. Larger ones would mostly take time.
const MAX_PIXELS: u64 = 1 << 16;
/// Smallest picture where the mean error of noise is known.
const MIN_NOISE_PIXELS: u32 = 2000;
/// Bytes after each row, which the encoder must not read.
const PADDING: usize = 3;

// Bits of the first byte.
const CAMERA: u8 = 1;
const CABAC: u8 = 1 << 1;
const SKIP_FRAMES: u8 = 1 << 2;
const SCENE_CHANGES: u8 = 1 << 3;
const LONG_TERM: u8 = 1 << 4;
const DEBLOCKING: u8 = 1 << 5;
const REPEAT_EDGES: u8 = 1 << 6;
const COLOR: u8 = 1 << 7;

// Bits of the byte of each frame.
const KEY_FRAME: u8 = 1;
/// The time can be any number.
const ANY_TIME: u8 = 1 << 1;
/// Another size than the one of the encoder.
const WRONG_SIZE: u8 = 1 << 2;

/// Frames that follow each other at a normal speed.
const STEP_MS: i64 = 33;

impl Input<'_> {
    fn u32(&mut self) -> u32 {
        u32::from(self.u16()) | u32::from(self.u16()) << 16
    }

    /// A small number, or any number.
    fn small(&mut self) -> u32 {
        match self.byte() {
            255 => self.u32(),
            value => value.into(),
        }
    }

    fn quantizer(&mut self) -> Option<u8> {
        Some(self.byte()).filter(|&value| value != 255)
    }
}

/// Reads the settings. The first ones matter the most.
fn config(input: &mut Input<'_>) -> EncoderConfig {
    let options = input.byte();
    let [width, height] = [(); 2].map(|()| match input.byte() {
        255 => input.u32(),
        value => 16 + u32::from(value),
    });
    let mut config = EncoderConfig::new(width, height);
    if options & CAMERA != 0 {
        config.content = Content::Camera;
    }
    if options & CABAC != 0 {
        config.entropy_coding = EntropyCoding::Cabac;
    }
    config.skip_frames = options & SKIP_FRAMES != 0;
    config.detect_scene_changes = options & SCENE_CHANGES != 0;
    config.long_term_references = options & LONG_TERM != 0;
    config.deblocking = options & DEBLOCKING != 0;
    config.repeat_edges = options & REPEAT_EDGES != 0;
    let modes = input.byte();
    config.rate_control = [
        RateControl::Constant,
        RateControl::Quality,
        RateControl::Bitrate,
        RateControl::Timestamp,
    ][usize::from(modes & 3)];
    config.complexity = [Complexity::Low, Complexity::Medium, Complexity::High][usize::from(modes >> 2) % 3];
    config.slices = input.small();
    config.threads = input.small();
    config.key_frame_interval = input.small();
    config.quantizer = input.byte();
    config.min_quantizer = input.quantizer();
    config.max_quantizer = input.quantizer();
    config.frame_rate = match input.byte() {
        255 => f32::from_bits(input.u32()),
        value => f32::from(value) / 2.0,
    };
    config.bitrate = match input.byte() {
        255 => input.u32(),
        value => u32::from(value) * 20_000,
    };
    config.max_bitrate = match input.byte() {
        255 => None,
        254 => Some(input.u32()),
        value => Some(u32::from(value) * 20_000),
    };
    config.color = (options & COLOR != 0).then(|| ColorDescription {
        full_range: input.byte() & 1 != 0,
        primaries: input.byte(),
        transfer: input.byte(),
        matrix: input.byte(),
    });
    config
}

/// Creates the encoder. Checks that settings are only refused for the reasons that the documentation gives.
fn encoder(config: &EncoderConfig) -> Option<Encoder> {
    let blocks = u64::from(config.width.div_ceil(16)) * u64::from(config.height.div_ceil(16));
    let has_valid_size = config.width >= 16 && config.height >= 16 && blocks <= MAX_MACROBLOCKS;
    if has_valid_size && blocks * 256 > MAX_PIXELS {
        return None;
    }
    let is_constant = config.rate_control == RateControl::Constant;
    match Encoder::new(config.clone()) {
        Ok(encoder) => {
            assert!(has_valid_size && config.frame_rate > 0.0 && config.frame_rate.is_finite());
            assert!(config.quantizer <= 51 && (is_constant || config.bitrate > 0));
            Some(encoder)
        }
        Err(error) => {
            let is_right = match error {
                ConfigError::Size => !has_valid_size,
                ConfigError::FrameRate => !config.frame_rate.is_finite() || config.frame_rate <= 0.0,
                ConfigError::Quantizer => config.quantizer > 51,
                ConfigError::Bitrate => {
                    let is_low = config.bitrate < 60;
                    !is_constant && (is_low || config.max_bitrate.is_some_and(|max| max < config.bitrate))
                        || config.bitrate > 288_000_000
                }
                ConfigError::Slices => config.slices > 1,
                _ => false,
            };
            assert!(is_right, "{error} for {config:?}");
            None
        }
    }
}

/// An image that the input changes.
struct Picture {
    size: [usize; 2],
    planes: [Vec<u8>; 3],
}

impl Picture {
    fn new(width: u32, height: u32) -> Self {
        let size = [width, height].map(|len| len as usize);
        let plane = |[width, height]: [usize; 2]| vec![128; (width + PADDING) * height];
        let half = size.map(|len| len.div_ceil(2));
        Self {
            size,
            planes: [plane(size), plane(half), plane(half)],
        }
    }

    fn plane_size(&self, plane: usize) -> [usize; 2] {
        self.size.map(|len| if plane == 0 { len } else { len.div_ceil(2) })
    }

    fn image(&self) -> Image<'_> {
        let plane = |plane: usize| {
            let [width, height] = self.plane_size(plane);
            // The last row has no padding.
            let end = (width + PADDING) * height - PADDING;
            ImagePlane {
                data: &self.planes[plane][..end],
                stride: width + PADDING,
            }
        };
        let [width, height] = self.size.map(|len| u32::try_from(len).expect("the image is small"));
        Image::new(width, height, [0, 1, 2].map(plane)).expect("the planes are complete")
    }

    /// Changes an area: with one color, stripes, noise, or what is at another place, as when a window moves.
    fn draw(&mut self, input: &mut Input<'_>) {
        let [x, y, width, height, from_x, from_y] = [(); 6].map(|()| usize::from(input.byte()));
        let (kind, color) = (input.byte(), input.byte());
        for plane in 0..3 {
            let half = usize::from(plane > 0);
            let [plane_width, plane_height] = self.plane_size(plane);
            let stride = plane_width + PADDING;
            let old = (kind % 4 == 3).then(|| self.planes[plane].clone());
            for row in (y >> half)..((y + height) >> half).min(plane_height) {
                let columns = (x >> half)..((x + width) >> half).min(plane_width);
                for column in columns {
                    let value = match (kind % 4, &old) {
                        (0, _) => usize::from(color),
                        (1, _) => usize::from(color) * (1 + column / 3 + row / 5),
                        (3, Some(old)) => {
                            let from = [
                                (row + (from_y >> half)) % plane_height,
                                (column + (from_x >> half)) % plane_width,
                            ];
                            old[from[0] * stride + from[1]].into()
                        }
                        _ => (column * 7919 + row * 104_729 + usize::from(color)).wrapping_mul(0x9E37_79B9) >> 13,
                    };
                    self.planes[plane][row * stride + column] = value.to_le_bytes()[0];
                }
            }
        }
    }

    /// Returns the mean of the squares of the differences with the first planes of a frame, where it is the largest.
    fn error(&self, frame: &Frame, planes: usize) -> u64 {
        let errors = frame.planes().into_iter().take(planes).enumerate().map(|(p, plane)| {
            let rows = self.planes[p].chunks(self.plane_size(p)[0] + PADDING);
            mean_error(plane.rows().zip(rows), p == 0)
        });
        errors.max().unwrap_or(0)
    }
}

/// Returns the mean of the squares of the differences between two planes.
///
/// It can leave out the third samples from the edges of the macroblocks. In luma, the deblocking filter of H.264 adds a quarter of the
/// difference with the next sample, whatever it is. So a line can be wrong next to an edge of the picture, even in the best quality.
pub(super) fn mean_error<'a>(rows: impl Iterator<Item = (&'a [u8], &'a [u8])>, leaves_out_edges: bool) -> u64 {
    let is_filtered = |position: usize| leaves_out_edges && matches!(position % 16, 2 | 13);
    let (mut sum, mut count) = (0, 0);
    for (_, (row, expected)) in rows.enumerate().filter(|(y, _)| !is_filtered(*y)) {
        for (_, (a, b)) in row.iter().zip(expected).enumerate().filter(|(x, _)| !is_filtered(*x)) {
            sum += u64::from(a.abs_diff(*b)).pow(2);
            count += 1;
        }
    }
    sum / count
}

/// Decodes a packet, which must give one frame at once.
fn decode(decoder: &mut Decoder, packet: &[u8]) -> Frame {
    decoder.decode(packet).expect("the packet is valid");
    let frame = decoder.next_frame().expect("there is no delay");
    assert!(decoder.next_frame().is_none());
    frame
}

/// Largest error with this quantizer. The mean would be a twelfth of the square of its step if all the values were as
/// frequent, but the encoder leaves out the smallest ones.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It is small and positive.
pub(super) fn max_error(quantizer: u8) -> u64 {
    let step = 0.625 * 2f64.powf(f64::from(quantizer) / 6.0);
    (step * step / 3.0) as u64 + 1
}

pub(super) fn h264(data: &[u8]) {
    let mut input = Input(data);
    let config = config(&mut input);
    let Some(mut encoder) = encoder(&config) else {
        return;
    };
    // The packets depend on whether there are several threads, but not on their number.
    let mut same_config = config.clone();
    if config.threads > 1 {
        same_config.threads = config.threads.saturating_add(1);
    }
    let mut same = self::encoder(&same_config).expect("only the number of threads differs");

    let (mut picture, mut decoder) = (Picture::new(config.width, config.height), Decoder::default());
    let mut time = 0i64;
    let mut frames_since_key = None;
    for (kind, changes) in Packets(input) {
        let mut input = Input(changes);
        time = if kind & ANY_TIME == 0 {
            time.saturating_add(STEP_MS)
        } else {
            let [low, high] = [input.u32(), input.u32()].map(i64::from);
            low | high << 32
        };
        while !input.0.is_empty() {
            picture.draw(&mut input);
        }
        if kind & WRONG_SIZE != 0 {
            let other = Picture::new(config.width + 1, config.height);
            let result = encoder.encode(&other.image(), time, FrameFlags::default());
            assert_eq!(result, Err(EncodeError::WrongSize));
        }
        let mut flags = FrameFlags::default();
        flags.force_key_frame = kind & KEY_FRAME != 0;
        let result = encoder.encode(&picture.image(), time, flags);
        assert_eq!(result, same.encode(&picture.image(), time, flags), "{config:?}");
        let Some(packet) = result.unwrap_or_else(|error| panic!("{error}: {config:?}")) else {
            assert!(config.skip_frames && !flags.force_key_frame);
            continue;
        };

        let frame = decode(&mut decoder, packet.data);
        assert_eq!([frame.width(), frame.height()], [config.width & !1, config.height & !1]);
        if let Some(color) = config.color {
            let written = frame.color();
            assert_eq!(
                (written.full_range, written.primaries, written.transfer, written.matrix),
                (color.full_range, color.primaries, color.transfer, color.matrix)
            );
        }
        if packet.is_key_frame {
            let alone = decode(&mut Decoder::default(), packet.data);
            assert!(frame.planes() == alone.planes(), "a key frame needs nothing else");
            frames_since_key = Some(0);
        } else {
            assert!(!flags.force_key_frame);
            let count = frames_since_key.as_mut().expect("the first frame is a key frame");
            *count += 1;
            assert!(config.key_frame_interval == 0 || *count < config.key_frame_interval);
        }
        if config.rate_control == RateControl::Constant {
            // For the next frames, the encoder looks at the luma to find what moved or did not change, as openh264 does.
            let error = picture.error(&frame, if packet.is_key_frame { 3 } else { 1 });
            assert!(error <= max_error(config.quantizer), "{error}: {config:?}");
        }
    }

    if config.rate_control == RateControl::Constant && config.width * config.height >= MIN_NOISE_PIXELS {
        // A few macroblocks would not be enough for a mean.
        check_noise(&config, &mut encoder, &mut decoder, &mut picture, time);
    }
}

/// Encodes noise, whose error follows the quantizer more closely than the one of other pictures.
fn check_noise(config: &EncoderConfig, encoder: &mut Encoder, decoder: &mut Decoder, picture: &mut Picture, time: i64) {
    let mut random = Random::new(1);
    picture
        .planes
        .iter_mut()
        .flatten()
        .for_each(|sample| *sample = random.byte());
    let mut flags = FrameFlags::default();
    flags.force_key_frame = true;
    let packet = encoder.encode(&picture.image(), time, flags);
    let packet = packet
        .expect("the image is valid")
        .expect("a key frame is never left out");
    let frame = decode(decoder, packet.data);
    for (p, plane) in frame.planes().into_iter().enumerate() {
        let rows = picture.planes[p].chunks(picture.plane_size(p)[0] + PADDING);
        let error = mean_error(plane.rows().zip(rows), p == 0);
        let limits = noise_error(config.quantizer);
        // The quantizer of the chroma is lower if the one of the luma is high.
        let min = if p == 0 { *limits.start() } else { 0 };
        assert!(
            (min..=*limits.end()).contains(&error),
            "{error} in the noise of plane {p}, not {limits:?}: {config:?}"
        );
    }
}

/// Errors of noise with this quantizer, from the one of a key frame to the one of other frames: about a ninth and a fifth of the
/// square of its step, since the encoder rounds down more in the latter. They are smaller with the largest steps.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // They are small and positive.
pub(super) fn noise_error(quantizer: u8) -> RangeInclusive<u64> {
    let square = (0.625 * 2f64.powf(f64::from(quantizer) / 6.0)).powi(2);
    let min = if quantizer <= 42 { square * 0.08 } else { 0.0 };
    (min as u64).saturating_sub(1)..=(square * 0.22) as u64 + 1
}
