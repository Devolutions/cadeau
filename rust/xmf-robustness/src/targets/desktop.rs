//! The encoder of H.264 for remote desktops, with any images and hints.

use xmf_h264::{
    Area, AreaQuality, Complexity, Decoder, DecoderConfig, DesktopConfig, DesktopEncoder, EntropyCoding, FrameOptions,
    Image, ImagePlane, MovedArea, View,
};

use crate::input::{Input, Packets};

// Bits of the first byte.
const THREADS: u8 = 3;
const CABAC: u8 = 1 << 2;
const TWO_VIEWS: u8 = 1 << 3;
const SMALL_SLICES: u8 = 1 << 4;
const SMALL_FRAMES: u8 = 1 << 5;
const COMPLEXITY: u8 = 3 << 6;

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

struct Session {
    encoder: DesktopEncoder,
    decoder: Decoder,
    max_slice_size: Option<usize>,
    time: i64,
}

impl Session {
    /// Encodes and decodes a frame. Returns whether there was one, and the largest difference with the screen.
    fn encode(&mut self, screen: &Screen, options: &FrameOptions<'_>) -> Option<u8> {
        let packet = self.encoder.encode(&screen.image(), self.time, options);
        let packet = packet.expect("the image has the right size")?;
        if let Some(max_size) = self.max_slice_size {
            let starts = (0..packet.data.len()).filter(|&at| packet.data[at..].starts_with(&[0, 0, 0, 1]));
            let mut starts: Vec<usize> = starts.collect();
            starts.push(packet.data.len());
            assert!(starts.windows(2).all(|pair| pair[1] - pair[0] <= max_size));
        }
        for area in packet.changed {
            assert!(area.width > 0 && (area.left + area.width) as usize <= screen.width);
            assert!(area.height > 0 && (area.top + area.height) as usize <= screen.height);
        }
        self.decoder.decode(packet.data).expect("the packet is valid");
        let frame = self.decoder.next_frame().expect("the frame does not wait");
        let size = [frame.width(), frame.height()].map(|size| size as usize);
        assert_eq!(size, [screen.width & !1, screen.height & !1]);
        let rows = screen.planes[0].chunks_exact(screen.width);
        let differences = frame.planes()[0].rows().zip(rows).flat_map(|(a, b)| a.iter().zip(b));
        differences.map(|(a, b)| a.abs_diff(*b)).max()
    }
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
    let mut session = Session {
        max_slice_size: config.max_slice_size,
        encoder: DesktopEncoder::new(config).expect("the settings are valid"),
        decoder: Decoder::new(DecoderConfig {
            low_delay: true,
            ..DecoderConfig::default()
        }),
        time: 0,
    };
    let mut screens = [Screen::new(size[0], size[1]), Screen::new(size[0], size[1])];
    let mut best_quantizer = 22;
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
            let _: Result<(), _> = session.encoder.set_rate(bitrate, 10.0, None);
        }
        if kind & NEW_QUALITY != 0 {
            let [min, max] = [quality.area.top, quality.area.width].map(|value| value.to_le_bytes()[0]);
            if session.encoder.set_quality(min, max).is_ok() {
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
        frame.view = if view == 0 { View::Main } else { View::Auxiliary };
        session.time += if kind & LONG_PAUSE != 0 { 1000 } else { 33 };
        session.encode(screen, &frame);
    }

    // What stays becomes good, whatever came before.
    let mut difference = None;
    for _ in 0..MAX_LAST_FRAMES {
        session.time += 1000;
        match session.encode(&screens[0], &FrameOptions::default()) {
            Some(largest) => difference = Some(largest),
            // The connection is late.
            None if !session.encoder.is_complete(View::Main) => {}
            None => {
                if let Some(difference) = difference.filter(|_| best_quantizer <= 24) {
                    assert!(difference <= 70, "{difference}");
                }
                return;
            }
        }
    }
}
