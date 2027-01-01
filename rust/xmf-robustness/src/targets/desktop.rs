//! The encoder of H.264 for remote desktops, with any images and hints.

use std::ops::RangeInclusive;

use xmf_h264::{
    Area, AreaQuality, Complexity, ConfigError, Decoder, DecoderConfig, DesktopConfig, DesktopEncoder, EncodeError,
    EntropyCoding, Frame, FrameOptions, Image, ImagePlane, MovedArea, View,
};

use super::encoder::{max_error, mean_error, noise_error};
use crate::input::{Input, Packets};
use crate::Random;

/// Kind of drawing, modulo 16, that the strong filter changes a lot.
const EDGES: u8 = 9;

/// Largest difference in a good picture of `EDGES` with up to the quantizer 24, next to something that was rough. It is up to about 16
/// with a correct encoder, and 32 to 35 if it does not repair what the filter did.
const MAX_DIFFERENCE: u8 = 24;

/// Kind of drawing with gentle changes, modulo 16.
const GRADIENT: u8 = 5;

/// The encoder does not repair what the filter does with quantizers up to this much above the best one.
const FILTER_RANGE: u8 = 5;

// Bits of the first byte.
const THREADS: u8 = 3;
const CABAC: u8 = 1 << 2;
const TWO_VIEWS: u8 = 1 << 3;
const SMALL_SLICES: u8 = 1 << 4;
const SMALL_FRAMES: u8 = 1 << 5;
const COMPLEXITY: u8 = 3 << 6;

// Bits of the byte for settings with any value, which the encoder can refuse.
const ANY_FRAME_RATE: u8 = 1;
const ANY_BITRATE: u8 = 1 << 1;
const ANY_FRAME_SIZE: u8 = 1 << 2;
const ANY_SLICE_SIZE: u8 = 1 << 3;
const ANY_QUALITY: u8 = 1 << 4;
const ANY_THREADS: u8 = 1 << 5;
/// The long pauses are any times.
const ANY_TIMES: u8 = 1 << 6;

// Bits of the byte of each frame.
const KEY_FRAME: u8 = 1;
const REFRESH: u8 = 1 << 1;
/// The hints of the areas that changed are right.
const RIGHT_HINTS: u8 = 1 << 2;
/// They are any areas.
const WRONG_HINTS: u8 = 1 << 3;
const OTHER_VIEW: u8 = 1 << 4;
const NEW_RATE: u8 = 1 << 5;
const NEW_QUALITY: u8 = 1 << 6;
const LONG_PAUSE: u8 = 1 << 7;

const MAX_SLICE_SIZE: usize = 1100;
/// Frames to get the best quality in the end.
const MAX_LAST_FRAMES: usize = 40;

/// Sizes of pictures where noise has a known mean error, and where it is encoded fast.
const NOISE_PIXELS: RangeInclusive<usize> = 2000..=32_768;

/// An image that the input changes.
#[derive(Debug, Clone)]
struct Screen {
    width: usize,
    height: usize,
    planes: [Vec<u8>; 3],
}

impl Screen {
    fn new(width: usize, height: usize) -> Self {
        let chroma = vec![128; width.div_ceil(2) * height.div_ceil(2)];
        Self {
            width,
            height,
            planes: [vec![90; width * height], chroma.clone(), chroma],
        }
    }

    fn image(&self) -> Image<'_> {
        let chroma_stride = self.width.div_ceil(2);
        let [y, cb, cr] = &self.planes;
        let plane = |data, stride| ImagePlane { data, stride };
        let planes = [plane(y, self.width), plane(cb, chroma_stride), plane(cr, chroma_stride)];
        Image::new(as_u32(self.width), as_u32(self.height), planes).expect("the planes have the right size")
    }

    /// Returns the mean of the squares of the differences with a frame, in the plane where it is the largest.
    ///
    /// `quantizer` is the best one.
    fn error(&self, frame: &Frame, quantizer: u8) -> u64 {
        let errors = frame
            .planes()
            .into_iter()
            .zip(&self.planes)
            .enumerate()
            .map(|(p, (plane, samples))| {
                if p == 0 {
                    return self.luma_error(frame, quantizer);
                }
                mean_error(plane.rows().zip(samples.chunks(self.width.div_ceil(2))), false)
            });
        errors.max().unwrap_or(0)
    }

    /// Returns the mean of the squares of the differences with the luma of a frame.
    ///
    /// The strong deblocking filter of H.264 changes the third samples from the edges of the macroblocks by a quarter of the difference
    /// with the next ones, whatever it is. They can thus also be what it makes of the original, or between both. This is only right
    /// where a good quantizer is enough for the filter: the encoder must repair what a rough one did.
    fn luma_error(&self, frame: &Frame, quantizer: u8) -> u64 {
        let sample = |x: usize, y: usize| i32::from(self.planes[0][y * self.width + x]);
        let (mut sum, mut count) = (0, 0);
        let limits = FilterLimits::new(quantizer.saturating_add(FILTER_RANGE));
        for (y, row) in frame.planes()[0].rows().enumerate() {
            for (x, shown) in row.iter().enumerate() {
                let original = sample(x, y);
                let filtered = [
                    limits.strong_filter(x, self.width, |x| sample(x, y)),
                    limits.strong_filter(y, self.height, |y| sample(x, y)),
                ];
                let (mut lowest, mut highest) = (original, original);
                for filtered in filtered.into_iter().flatten() {
                    (lowest, highest) = (lowest.min(filtered), highest.max(filtered));
                }
                let shown = i32::from(*shown);
                sum += u64::from(shown.abs_diff(shown.clamp(lowest, highest))).pow(2);
                count += 1;
            }
        }
        sum / count
    }

    /// Changes an area: with one color, stripes, noise, or a copy of another part.
    fn draw(&mut self, area: &Area, kind: u8, from: [u32; 2]) {
        let old = self.planes.clone();
        for (p, plane) in self.planes.iter_mut().enumerate() {
            let half = u32::from(p > 0);
            let (width, height) = if p == 0 {
                (self.width, self.height)
            } else {
                (self.width.div_ceil(2), self.height.div_ceil(2))
            };
            let range = |start: u32, len: u32, size: usize| {
                let end = start.saturating_add(len).min(as_u32(size) << half);
                (start.min(end) >> half) as usize..(end >> half) as usize
            };
            for y in range(area.top, area.height, height) {
                for x in range(area.left, area.width, width) {
                    let seed = (x * 7919 + y * 104_729 + usize::from(kind) * 31) as u64;
                    let noise = (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & 0xFF;
                    let sample = match kind % 4 {
                        _ if kind % 16 == EDGES => edges(p, x, y),
                        0 => usize::from(kind),
                        1 => usize::from(kind) * (x / 3 + y / 5),
                        2 => noise,
                        _ => {
                            let [from_x, from_y] = from.map(|value| (value >> half) as usize);
                            let x = (from_x + x).saturating_sub(area.left as usize >> half).min(width - 1);
                            let y = (from_y + y).saturating_sub(area.top as usize >> half).min(height - 1);
                            usize::from(old[p][y * width + x])
                        }
                    };
                    plane[y * width + x] = sample.to_le_bytes()[0];
                }
            }
        }
    }
}

/// A picture that the strong deblocking filter changes a lot, but only with a rough quantizer: small steps at the edges of the
/// macroblocks, and a large one next to them.
fn edges(plane: usize, x: usize, y: usize) -> usize {
    match (x % 16, y / 4 % 2) {
        _ if plane > 0 => 128,
        (1 | 14, _) => 90,
        (2 | 13, _) => 95,
        (3..=7, 0) => 220,
        (3..=7, _) => 10,
        _ => 100,
    }
}

/// The differences that the deblocking filter of H.264 changes.
#[derive(Debug, Clone, Copy)]
struct FilterLimits {
    across: i32,
    inside: i32,
}

impl FilterLimits {
    /// What a good quantizer changes of the original, which the filter does not see.
    const MARGIN: i32 = 3;

    fn new(quantizer: u8) -> Self {
        const ALPHA: [u8; 36] = [
            4, 4, 5, 6, 7, 8, 9, 10, 12, 13, 15, 17, 20, 22, 25, 28, 32, 36, 40, 45, 50, 56, 63, 71, 80, 90, 101, 113,
            127, 144, 162, 182, 203, 226, 255, 255,
        ];
        const BETA: [u8; 36] = [
            2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15, 16,
            16, 17, 17, 18, 18,
        ];
        let limit = |limits: [u8; 36]| {
            let position = usize::from(quantizer.clamp(16, 51)) - 16;
            i32::from(limits[position])
        };
        Self {
            across: limit(ALPHA) / 4 + 2 + Self::MARGIN,
            inside: limit(BETA) + Self::MARGIN,
        }
    }

    /// Returns what the strong filter makes of the sample at a position in a row or a column, if it is the third one from an edge
    /// between two macroblocks, and if the filter works there. `len` is the length of the row or of the column.
    fn strong_filter(&self, position: usize, len: usize, sample: impl Fn(usize) -> i32) -> Option<i32> {
        // The fourth sample, then those up to the edge, and the two after it.
        let others = match position % 16 {
            13 if position + 4 < len => [position - 1, position + 1, position + 2, position + 3, position + 4],
            2 if position > 3 && position + 1 < len => {
                [position + 1, position - 1, position - 2, position - 3, position - 4]
            }
            _ => return None,
        };
        let third = sample(position);
        let [fourth, second, first, first_across, second_across] = others.map(sample);
        let is_filtered = (first - first_across).abs() < self.across
            && [(second, first), (third, first), (second_across, first_across)]
                .into_iter()
                .all(|(a, b)| (a - b).abs() < self.inside);
        is_filtered.then_some((2 * fourth + 3 * third + second + first + first_across + 4) >> 3)
    }
}

fn as_u32(value: usize) -> u32 {
    u32::try_from(value).expect("the sizes are small")
}

fn area(input: &mut Input<'_>) -> Area {
    let [left, top, width, height] = [(); 4].map(|()| match input.byte() {
        255 => u32::MAX - u32::from(input.byte()),
        value => u32::from(value),
    });
    Area {
        left,
        top,
        width,
        height,
    }
}

/// Checks that a frame is the same as the previous one of its view, except in some areas.
fn check_unchanged(frame: &Frame, previous: &Frame, areas: &[Area]) {
    for (p, (plane, previous)) in frame.planes().into_iter().zip(previous.planes()).enumerate() {
        let half = u32::from(p > 0);
        for (y, (row, previous)) in plane.rows().zip(previous.rows()).enumerate() {
            if row == previous {
                continue;
            }
            for x in (0..row.len()).filter(|&x| row[x] != previous[x]) {
                let [column, line] = [x, y].map(|value| as_u32(value) << half);
                let has = |start: u32, len: u32, value: u32| (start..start + len).contains(&value);
                let is_known = areas
                    .iter()
                    .any(|area| has(area.left, area.width, column) && has(area.top, area.height, line));
                assert!(is_known, "plane {p} changed at {column}, {line}: {areas:?}");
            }
        }
    }
}

fn new_decoder() -> Decoder {
    Decoder::new(DecoderConfig {
        low_delay: true,
        ..DecoderConfig::default()
    })
}

/// A decoder that starts when a refresh does.
struct Late {
    decoder: Decoder,
    /// Number of frames after which the picture must be right.
    frames: u32,
}

struct Session {
    encoder: DesktopEncoder,
    /// Gets the same images, and must give the same packets.
    same: DesktopEncoder,
    decoder: Decoder,
    /// A decoder that started at the last key frame.
    joined: Decoder,
    late: Option<Late>,
    /// The last frame of each view.
    shown: [Option<Frame>; 2],
    /// Whether an image can be refused, because of unusual settings.
    can_fail: bool,
    time: i64,
}

impl Session {
    /// Encodes and decodes a frame. Returns whether there was one.
    fn encode(&mut self, screen: &Screen, options: &FrameOptions<'_>) -> bool {
        let (image, config) = (screen.image(), self.encoder.config().clone());
        let result = self.encoder.encode(&image, self.time, options);
        assert_eq!(result, self.same.encode(&image, self.time, options));
        let packet = match result {
            Ok(Some(packet)) => packet,
            Ok(None) => return false,
            Err(error) => {
                assert!(self.can_fail && error == EncodeError::TooLarge, "{error}: {config:?}");
                self.late = None;
                return false;
            }
        };
        if let Some(max_size) = config.max_slice_size {
            let starts = (0..packet.data.len()).filter(|&at| packet.data[at..].starts_with(&[0, 0, 0, 1]));
            let mut starts: Vec<usize> = starts.collect();
            starts.push(packet.data.len());
            assert!(starts.windows(2).all(|pair| pair[1] - pair[0] <= max_size));
        }
        for area in packet.changed.iter().chain(packet.new_content) {
            assert!(area.width > 0 && (area.left + area.width) as usize <= screen.width);
            assert!(area.height > 0 && (area.top + area.height) as usize <= screen.height);
        }
        self.decoder.decode(packet.data).expect("the packet is valid");
        let frame = self.decoder.next_frame().expect("the frame does not wait");
        let size = [frame.width(), frame.height()].map(|size| size as usize);
        assert_eq!(size, [screen.width & !1, screen.height & !1]);

        let view = usize::from(options.view == View::Auxiliary);
        if let Some(previous) = &self.shown[view] {
            check_unchanged(&frame, previous, packet.changed);
        }
        // The first picture of the other view has no reference either, but no decoder can start there.
        let starts = (0..packet.data.len()).filter(|&at| packet.data[at..].starts_with(&[0, 0, 1]));
        let is_idr = starts
            .into_iter()
            .any(|at| packet.data.get(at + 3).is_some_and(|unit| unit & 31 == 5));
        assert!(packet.is_key_frame || !is_idr);
        if is_idr {
            self.joined = new_decoder();
        }
        self.joined
            .decode(packet.data)
            .expect("nothing before the key frame is needed");
        let joined = self.joined.next_frame().expect("the frame does not wait");
        assert!(joined == frame, "the picture depends on what is before the key frame");

        if packet.is_key_frame {
            self.late = None;
        } else if options.refresh {
            self.late = Some(Late {
                decoder: new_decoder(),
                frames: config.refresh_frames.max(1),
            });
        }
        if let Some(Late { decoder, frames }) = &mut self.late {
            decoder.decode(packet.data).expect("a decoder can start at a refresh");
            *frames = frames.saturating_sub(1);
            match decoder.next_frame() {
                Some(late) => assert!(late == frame, "the refresh is not complete"),
                None => assert!(*frames > 0, "the refresh takes too long"),
            }
        }
        self.shown[view] = Some(frame);
        true
    }

    /// Encodes an image until nothing is left to send. Returns whether that is so.
    fn complete(&mut self, screen: &Screen, view: View) -> bool {
        let mut options = FrameOptions::default();
        options.view = view;
        (0..MAX_LAST_FRAMES).any(|_| {
            self.time = self.time.saturating_add(1000);
            !self.encode(screen, &options) && self.encoder.is_complete(view)
        })
    }

    /// Returns the largest difference between the luma of an image and of the main view, in the first columns.
    fn largest_difference(&self, screen: &Screen, columns: usize) -> u8 {
        let frame = self.shown[0].as_ref().expect("the view has a frame");
        let rows = frame.planes()[0].rows().zip(screen.planes[0].chunks(screen.width));
        let differences =
            rows.flat_map(|(shown, row)| shown.iter().zip(row).take(columns).map(|(a, b)| a.abs_diff(*b)));
        differences.max().unwrap_or(0)
    }

    /// Returns the error of what the decoder shows of a view.
    fn error(&self, screen: &Screen, view: View, best_quantizer: u8) -> u64 {
        let frame = self.shown[usize::from(view == View::Auxiliary)].as_ref();
        screen.error(frame.expect("the view has a frame"), best_quantizer)
    }
}

/// Checks that settings are only refused for the reasons that the documentation gives.
fn check_refused(config: &DesktopConfig, error: ConfigError) {
    let is_right = match error {
        ConfigError::FrameRate => !(1.0..=60.0).contains(&config.frame_rate),
        ConfigError::Bitrate => (1..10_000).contains(&config.bitrate) || config.bitrate > 288_000_000,
        ConfigError::Quantizer => {
            config.min_quantizer < 12 || config.max_quantizer > 51 || config.min_quantizer > config.max_quantizer
        }
        ConfigError::PacketSize => [config.max_slice_size, config.max_frame_size]
            .iter()
            .any(|size| size.is_some_and(|size| size < 1000)),
        _ => false,
    };
    assert!(is_right, "{error}: {config:?}");
}

pub(crate) fn desktop(data: &[u8]) {
    let mut input = Input(data);
    let options = input.byte();
    let size = [(); 2].map(|()| 16 + usize::from(input.byte()));
    let mut config = DesktopConfig::new(as_u32(size[0]), as_u32(size[1]));
    config.threads = u32::from(options & THREADS) + 1;
    config.two_views = options & TWO_VIEWS != 0;
    config.max_slice_size = (options & SMALL_SLICES != 0).then_some(MAX_SLICE_SIZE);
    config.max_frame_size = (options & SMALL_FRAMES != 0).then_some(2000);
    if options & CABAC != 0 {
        config.entropy_coding = EntropyCoding::Cabac;
    }
    config.complexity = match options & COMPLEXITY {
        0 => Complexity::Low,
        0x40 => Complexity::Medium,
        _ => Complexity::High,
    };
    config.bitrate = match input.u16() {
        0 => 0,
        rate => 10_000 + u32::from(rate) * 100,
    };
    config.refresh_frames = u32::from(input.byte());
    let any = input.byte();
    let mut number = || u32::from(input.u16()) | u32::from(input.u16()) << 16;
    if any & ANY_FRAME_RATE != 0 {
        config.frame_rate = f32::from_bits(number());
    }
    if any & ANY_BITRATE != 0 {
        config.bitrate = number();
    }
    if any & ANY_FRAME_SIZE != 0 {
        config.max_frame_size = Some(number() as usize);
    }
    if any & ANY_SLICE_SIZE != 0 {
        config.max_slice_size = Some(number() as usize);
    }
    if any & ANY_QUALITY != 0 {
        [config.min_quantizer, config.max_quantizer, ..] = number().to_le_bytes();
    }
    if any & ANY_THREADS != 0 {
        config.threads = number();
    }
    let create = || DesktopEncoder::new(config.clone());
    let (encoder, same) = match (create(), create()) {
        (Ok(encoder), Ok(same)) => (encoder, same),
        (Err(error), _) | (_, Err(error)) => {
            assert_ne!(any, 0, "{error}: {config:?}");
            return check_refused(&config, error);
        }
    };
    let mut best_quantizer = config.min_quantizer;
    let mut session = Session {
        encoder,
        same,
        decoder: new_decoder(),
        joined: new_decoder(),
        late: None,
        shown: [None, None],
        can_fail: any != 0,
        time: 0,
    };
    let mut screens = [Screen::new(size[0], size[1]), Screen::new(size[0], size[1])];
    for (kind, packet) in Packets(input) {
        let mut input = Input(packet);
        let view = usize::from(options & TWO_VIEWS != 0 && kind & OTHER_VIEW != 0);
        let screen = &mut screens[view];
        let (mut changed, mut moved) = (Vec::new(), Vec::new());
        let quality = AreaQuality {
            area: area(&mut input),
            quantizer_offset: i8::from_le_bytes([input.byte()]),
        };
        while !input.0.is_empty() && changed.len() < 8 {
            let area = area(&mut input);
            let from = [input.byte(), input.byte()].map(u32::from);
            let kind = input.byte();
            screen.draw(&area, kind, from);
            changed.push(area);
            if kind % 4 == 3 || kind % 32 == 4 {
                moved.push(MovedArea { from, to: area });
            }
        }
        if kind & NEW_RATE != 0 {
            let bitrate = quality.area.left.saturating_mul(1000);
            // Some values are not valid.
            let results =
                [&mut session.encoder, &mut session.same].map(|encoder| encoder.set_rate(bitrate, 10.0, None));
            assert_eq!(results[0], results[1]);
        }
        if kind & NEW_QUALITY != 0 {
            let [min, max] = [quality.area.top, quality.area.width].map(|value| value.to_le_bytes()[0]);
            let results = [&mut session.encoder, &mut session.same].map(|encoder| encoder.set_quality(min, max));
            assert_eq!(results[0], results[1]);
            if results[0].is_ok() {
                best_quantizer = min;
            }
        }
        if kind & WRONG_HINTS != 0 {
            changed.truncate(1);
        }
        let mut frame = FrameOptions::default();
        frame.key_frame = kind & KEY_FRAME != 0;
        frame.refresh = kind & REFRESH != 0;
        frame.changed = (kind & (RIGHT_HINTS | WRONG_HINTS) != 0).then_some(&changed);
        frame.moved = &moved;
        frame.quality = if kind & NEW_QUALITY != 0 {
            std::slice::from_ref(&quality)
        } else {
            &[]
        };
        if kind & WRONG_HINTS != 0 {
            frame.new_content = &changed;
        }
        frame.view = if view == 0 { View::Main } else { View::Auxiliary };
        session.time = match kind & LONG_PAUSE {
            0 => session.time.saturating_add(33),
            _ if any & ANY_TIMES == 0 => session.time.saturating_add(1000),
            _ => i64::from(quality.area.left) << 32 | i64::from(quality.area.top),
        };
        session.encode(screen, &frame);
    }

    // What stays becomes good, whatever came before.
    for (i, view) in [View::Main, View::Auxiliary].into_iter().enumerate() {
        if (i == 0 || options & TWO_VIEWS != 0) && session.complete(&screens[i], view) {
            let error = session.error(&screens[i], view, best_quantizer);
            assert!(
                error <= max_error(best_quantizer),
                "{error} in {view:?} with the quantizer {best_quantizer}"
            );
        }
    }

    // Noise shows best whether the encoder knows the quality that the decoder has.
    if NOISE_PIXELS.contains(&(size[0] * size[1])) {
        // From half a bit to 8 bits for each pixel of a frame: the first ones are rough, or slightly worse than the best quality.
        let any = data.iter().fold(0, |sum: u8, &byte| sum.wrapping_add(byte));
        let bitrate = as_u32(size[0] * size[1]) * (5 + 5 * u32::from(any % 16));
        for encoder in [&mut session.encoder, &mut session.same] {
            encoder.set_rate(bitrate, 10.0, None).expect("the rate is valid");
        }
        let screen = &mut screens[0];
        let mut random = Random::new(1);
        screen
            .planes
            .iter_mut()
            .flatten()
            .for_each(|sample| *sample = random.byte());
        if session.complete(screen, View::Main) {
            let error = session.error(screen, View::Main, best_quantizer);
            let max = *noise_error(best_quantizer).end();
            assert!(
                error <= max,
                "{error} in the noise with the quantizer {best_quantizer}, not {max}"
            );
        }

        // The same for what the filter does between rough macroblocks and good ones.
        let screen = &mut screens[0];
        let whole = Area {
            left: 0,
            top: 0,
            width: as_u32(size[0]),
            height: as_u32(size[1]),
        };
        screen.draw(&whole, EDGES, [0; 2]);
        if session.complete(screen, View::Main) {
            let error = session.error(screen, View::Main, best_quantizer);
            let max = max_error(best_quantizer);
            assert!(
                error <= max,
                "{error} at the edges with the quantizer {best_quantizer}, not {max}"
            );

            // A rough change next to good macroblocks must not stay visible in them.
            let (middle, height) = (whole.width / 32 * 16, whole.height);
            let right = Area {
                left: middle,
                top: 0,
                width: whole.width - middle,
                height,
            };
            screen.draw(&right, GRADIENT, [0; 2]);
            for encoder in [&mut session.encoder, &mut session.same] {
                encoder.set_quality(51, 51).expect("the quality is valid");
            }
            session.encode(screen, &FrameOptions::default());
            for encoder in [&mut session.encoder, &mut session.same] {
                encoder.set_quality(best_quantizer, 51).expect("the quality is valid");
            }
            if best_quantizer <= 24 && session.complete(screen, View::Main) {
                let largest = session.largest_difference(screen, middle as usize);
                assert!(
                    largest <= MAX_DIFFERENCE,
                    "a difference of {largest} next to what was rough, with the quantizer {best_quantizer}"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strong_filter_is_the_one_of_the_standard() {
        let limits = FilterLimits::new(27);
        // A hard edge three samples after the one of the macroblocks, then three samples before it.
        let after: Vec<i32> = (0..20).map(|x| if x < 19 { 90 } else { 242 }).collect();
        let before: Vec<i32> = (0..20).map(|x| if x < 13 { 242 } else { 90 }).collect();
        for (row, changed) in [(after, 18), (before, 13)] {
            for x in 0..row.len() {
                let expected = match x {
                    _ if x == changed => Some(128),
                    13 | 18 => Some(90),
                    _ => None,
                };
                assert_eq!(limits.strong_filter(x, row.len(), |x| row[x]), expected, "{x}");
            }
        }
    }

    #[test]
    fn only_rough_quantizers_filter_the_edges() {
        let filter = |quantizer| {
            let limits = FilterLimits::new(quantizer);
            limits.strong_filter(18, 32, |x| i32::try_from(edges(0, x, 0)).expect("a sample"))
        };
        assert_eq!(filter(27), None);
        assert_eq!(filter(37), Some(127));
    }
}
