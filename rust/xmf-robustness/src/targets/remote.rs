//! The pictures of remote desktops with all their colors: the encoder with any image and hint, and the joiner with any picture.

use xmf_color::{Plane, Rect};
use xmf_desktop::{
    AuxiliaryPicture, Colors, EncodeOptions, Encoder, EncoderConfig, EntropyCoding, Joiner, MainChroma, MovedRect,
    PacketInfo, Picture, PictureFormat, Planes, Source, Surface, View,
};
use xmf_h264::{Decoder, DecoderConfig};

use crate::input::{Input, Packets};

const PIXEL: usize = 4;
const BLOCK: usize = 16;
const COLORS: [Colors; 3] = [Colors::Yuv420, Colors::Yuv444, Colors::Yuv444V2];

// Bits of the second byte of the encoder.
const THREADS: u8 = 3;
const CABAC: u8 = 1 << 2;
const LATE: u8 = 1 << 3;
const FEW_AREAS: u8 = 1 << 4;
const BITRATE: u8 = 1 << 5;
const SMALL_FRAMES: u8 = 1 << 6;
const CROPPING: u8 = 1 << 7;

// Bits of the byte of each image.
const KEY_FRAME: u8 = 1;
const REFRESH: u8 = 1 << 1;
/// The hints say all that changed, and maybe more.
const RIGHT_HINTS: u8 = 1 << 2;
const WRONG_HINTS: u8 = 1 << 3;
/// The caller gives the planes of the main picture.
const PLANES: u8 = 1 << 4;
/// Also when the auxiliary picture is made.
const NEW_SETTINGS: u8 = 1 << 5;
/// The client takes at most one packet. If there is another one, the next one must be a key frame.
const LOST_PACKET: u8 = 1 << 6;
const LONG_PAUSE: u8 = 1 << 7;

/// Far below this, a block with noise does not fit in any packet, and the image never gets complete.
const MIN_BITRATE: u32 = 200_000;
/// Images to get the best quality in the end.
const MAX_LAST_IMAGES: usize = 300;
/// What the surface has before something is drawn. The joiner writes 255 for alpha.
const NOT_DRAWN: u8 = 3;
/// Bytes after each row.
const PADDING: usize = 4;

/// An image in BGRA.
#[derive(Clone)]
struct Screen {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Screen {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![NOT_DRAWN; (width * PIXEL + PADDING) * height],
        }
    }

    fn stride(&self) -> usize {
        self.width * PIXEL + PADDING
    }

    fn whole(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }

    fn source(&self) -> Source<'_> {
        Source {
            data: &self.data,
            stride: self.stride(),
            width: self.width,
            height: self.height,
        }
    }

    fn surface(&mut self) -> Surface<'_> {
        let stride = self.stride();
        Surface {
            data: &mut self.data,
            stride,
            width: self.width,
            height: self.height,
        }
    }

    /// The pixels of an area that are inside of the screen.
    fn pixels(&self, area: &Rect) -> impl Iterator<Item = [usize; 2]> {
        let range = |start: usize, len: usize, size: usize| start.min(size)..start.saturating_add(len).min(size);
        let columns = range(area.x, area.width, self.width);
        range(area.y, area.height, self.height).flat_map(move |y| columns.clone().map(move |x| [x, y]))
    }

    fn pixel(&self, [x, y]: [usize; 2]) -> &[u8] {
        &self.data[y * self.stride() + x * PIXEL..][..PIXEL]
    }

    /// Changes an area: with one color, colored lines, noise, or a copy of another part.
    fn draw(&mut self, area: &Rect, kind: u8, from: [usize; 2]) {
        let old = self.clone();
        let stride = self.stride();
        for [x, y] in self.pixels(area) {
            let seed = (x * 7919 + y * 104_729 + usize::from(kind) * 31) as u64;
            let noise = (seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32).to_le_bytes();
            let color = match kind % 4 {
                0 => [kind, kind.wrapping_mul(3), 255 - kind],
                1 => [[250, 250, 250], [200, 30, 20], [10, 160, 40]][(x / 2 + y / 7 + usize::from(kind / 4)) % 3],
                2 => [noise[0], noise[1], noise[2]],
                _ => {
                    let x = from[0].saturating_add(x - area.x).min(self.width - 1);
                    let y = from[1].saturating_add(y - area.y).min(self.height - 1);
                    let pixel = old.pixel([x, y]);
                    [pixel[0], pixel[1], pixel[2]]
                }
            };
            self.data[y * stride + x * PIXEL..][..3].copy_from_slice(&color);
        }
    }

    /// Draws with the joiner, and checks that only the areas are drawn if it succeeds, and nothing otherwise.
    fn join(&mut self, joiner: &mut Joiner, view: View, areas: &[Rect]) -> bool {
        let before = self.clone();
        let is_drawn = joiner.draw(view, self.surface(), areas).is_ok();
        let mut expected = vec![false; self.width * self.height];
        for area in areas.iter().filter(|_| is_drawn) {
            for [x, y] in self.pixels(area) {
                expected[y * self.width + x] = true;
            }
        }
        for [x, y] in self.pixels(&self.whole()) {
            let (new, old) = (self.pixel([x, y]), before.pixel([x, y]));
            assert!(new == old || expected[y * self.width + x] && new[3] == 255);
        }
        let (stride, end) = (self.stride(), self.width * PIXEL);
        assert!(self.data.chunks(stride).all(|row| row[end..] == [NOT_DRAWN; PADDING]));
        is_drawn
    }
}

fn area(input: &mut Input<'_>) -> Rect {
    let [x, y, width, height] = [(); 4].map(|()| match input.byte() {
        255 => usize::MAX - usize::from(input.byte()),
        value => usize::from(value),
    });
    Rect { x, y, width, height }
}

/// What gets the packets.
struct Client {
    decoder: Decoder,
    joiner: Joiner,
    screen: Screen,
    /// Whether it got a key frame.
    has_started: bool,
}

impl Client {
    fn update(&mut self, encoder: &mut Encoder, max_areas: Option<usize>, max_packets: usize) {
        for _ in 0..max_packets {
            let Some(packet) = encoder.next_packet() else {
                return;
            };
            let info = PacketInfo::new(packet.data);
            assert!(info.has_picture && info.is_key_frame == packet.is_key_frame);
            assert!(!packet.is_key_frame || info.coded_size.is_some() && info.codec.is_some());
            assert!(packet.areas.len() <= max_areas.unwrap_or(usize::MAX));
            for area in packet.areas {
                assert!(area.width > 0 && area.x + area.width <= self.screen.width);
                assert!(area.height > 0 && area.y + area.height <= self.screen.height);
            }
            self.has_started |= packet.is_key_frame;
            assert!(self.has_started);
            self.decoder.decode(packet.data).expect("the packet is valid");
            let frame = self.decoder.next_frame().expect("the frame does not wait");
            self.joiner.take_frame(packet.view, &frame);
            assert!(self.screen.join(&mut self.joiner, packet.view, packet.areas));
        }
    }

    /// Checks that each block shows one of the pictures, and not a mix of old ones.
    fn check(&mut self, colors: Colors) {
        let whole = [self.screen.whole()];
        let mut images = vec![];
        for view in [View::Main, View::Auxiliary] {
            let mut image = Screen::new(self.screen.width, self.screen.height);
            if image.join(&mut self.joiner, view, &whole) {
                images.push(image);
            }
        }
        assert!(!images.is_empty() && (images.len() == 1 || colors != Colors::Yuv420));
        for y in (0..self.screen.height).step_by(BLOCK) {
            for x in (0..self.screen.width).step_by(BLOCK) {
                let block = Rect {
                    x,
                    y,
                    width: BLOCK,
                    height: BLOCK,
                };
                let is_same = |image: &Screen| {
                    self.screen
                        .pixels(&block)
                        .all(|at| image.pixel(at) == self.screen.pixel(at))
                };
                assert!(images.iter().any(is_same), "the block at {x}, {y} is old");
            }
        }
    }
}

/// The samples of a gray picture: the luma is a channel of the image.
fn gray(screen: &Screen, (width, height): (usize, usize)) -> [Vec<u8>; 2] {
    let luma = (0..width * height).map(|i| {
        let at = [(i % width).min(screen.width - 1), (i / width).min(screen.height - 1)];
        screen.pixel(at)[1]
    });
    [luma.collect(), vec![128; width * height / 2]]
}

pub(super) fn encoder(data: &[u8]) {
    let mut input = Input(data);
    let colors = COLORS[usize::from(input.byte() % 3)];
    let options = input.byte();
    let size = [(); 2].map(|()| 1 + usize::from(input.byte()));
    let mut config = EncoderConfig::new(size[0], size[1]);
    config.colors = colors;
    config.cropping = options & CROPPING != 0 && colors == Colors::Yuv420 && size.iter().all(|&len| len > 15);
    config.threads = u32::from(options & THREADS) + 1;
    config.bitrate = (options & BITRATE != 0).then(|| MIN_BITRATE + u32::from(input.u16()) * 100);
    config.max_frame_size = (options & SMALL_FRAMES != 0).then_some(2000);
    config.max_areas = (options & FEW_AREAS != 0).then(|| input.byte().into());
    if options & CABAC != 0 {
        config.entropy_coding = EntropyCoding::Cabac;
    }
    if options & LATE != 0 {
        config.auxiliary_picture = AuxiliaryPicture::WhenStill;
    }
    let max_areas = config.max_areas.map(|limit| limit.max(1));
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let mut client = Client {
        decoder: Decoder::new(DecoderConfig {
            low_delay: true,
            ..DecoderConfig::default()
        }),
        joiner: Joiner::new(colors, MainChroma::Average),
        screen: Screen::new(size[0], size[1]),
        has_started: false,
    };
    let mut screen = Screen::new(size[0], size[1]);
    let mut time = 0;
    for (kind, packet) in Packets(input) {
        let mut input = Input(packet);
        let (mut changed, mut moved) = (Vec::new(), Vec::new());
        let numbers = area(&mut input);
        while !input.0.is_empty() && changed.len() < 8 {
            let area = area(&mut input);
            let from = [input.byte(), input.byte()].map(usize::from);
            let kind = input.byte();
            screen.draw(&area, kind, from);
            changed.push(area);
            if kind % 4 == 3 || kind % 32 == 4 {
                moved.push(MovedRect { from, to: area });
            }
        }
        if kind & NEW_SETTINGS != 0 {
            let bitrate = u32::try_from(numbers.x)
                .ok()
                .and_then(|value| value.checked_mul(10_000));
            if bitrate.map_or(true, |bitrate| bitrate >= MIN_BITRATE) {
                encoder.set_rate(bitrate, 10.0, None).expect("the rate is valid");
            }
            let [min, max] = [numbers.y, numbers.width].map(|value| value.to_le_bytes()[0]);
            // Some values are not valid.
            let _: Result<(), _> = encoder.set_quality(min, max);
            encoder.set_auxiliary_picture(match numbers.height % 3 {
                0 => AuxiliaryPicture::Together,
                1 => AuxiliaryPicture::WhenStill,
                _ => AuxiliaryPicture::Never,
            });
        }
        if kind & WRONG_HINTS != 0 {
            changed.truncate(1);
        }
        let options = EncodeOptions {
            key_frame: kind & KEY_FRAME != 0,
            refresh: kind & REFRESH != 0,
            changed: (kind & (RIGHT_HINTS | WRONG_HINTS) != 0).then_some(&changed),
            moved: &moved,
        };
        time += if kind & LONG_PAUSE != 0 { 1000 } else { 33 };
        if kind & PLANES != 0 {
            let (width, height) = encoder.picture_size();
            let [luma, chroma] = gray(&screen, (width, height));
            let plane = |data, stride| Plane { data, stride };
            let planes = if kind & REFRESH != 0 {
                Planes::I420([
                    plane(&luma, width),
                    plane(&chroma, width / 2),
                    plane(&chroma, width / 2),
                ])
            } else {
                Planes::Nv12([plane(&luma, width), plane(&chroma, width)])
            };
            let picture = Picture { planes, width, height };
            let result = encoder.encode_picture(View::Main, &picture, time, &options);
            result.expect("the picture has the right size");
            if colors != Colors::Yuv420 && kind & LONG_PAUSE != 0 {
                let result = encoder.encode_picture(View::Auxiliary, &picture, time, &options);
                result.expect("the picture has the right size");
            }
        } else {
            let result = encoder.encode(screen.source(), time, &options);
            result.expect("the image has the right size");
        }
        client.update(&mut encoder, max_areas, if kind & LOST_PACKET != 0 { 1 } else { 2 });
    }

    // What stays becomes good, whatever came before, also during a pause of the auxiliary picture.
    for _ in 0..MAX_LAST_IMAGES {
        time += 1000;
        encoder
            .encode(screen.source(), time, &EncodeOptions::default())
            .expect("the image has the right size");
        client.update(&mut encoder, max_areas, 2);
        if encoder.is_complete() {
            client.check(colors);
            if encoder.config().auxiliary_picture != AuxiliaryPicture::Never {
                return;
            }
            encoder.set_auxiliary_picture(AuxiliaryPicture::Together);
        }
    }
    panic!("the client never gets the best quality");
}

pub(super) fn joiner(data: &[u8]) {
    let mut input = Input(data);
    let colors = COLORS[usize::from(input.byte() % 3)];
    let main_chroma = [MainChroma::Detect, MainChroma::Average, MainChroma::First][usize::from(input.byte() % 3)];
    let mut joiner = Joiner::new(colors, main_chroma);
    #[allow(clippy::needless_update)] // There can be other fields later.
    let mut decoder = Decoder::new(DecoderConfig {
        max_frame_pixels: 1 << 16,
        low_delay: true,
        ..DecoderConfig::default()
    });
    let mut screen = Screen::new(1 + usize::from(input.byte()), 1 + usize::from(input.byte()));
    for (kind, packet) in Packets(input) {
        let view = if kind & 1 == 0 { View::Main } else { View::Auxiliary };
        match kind >> 1 & 7 {
            // Packets, whose frames can have any size.
            0..=3 => {
                let info = PacketInfo::new(packet);
                assert!(info.has_picture || !info.is_key_frame);
                assert!(info.codec.map_or(true, |name| name.len() == 11));
                if let Some((width, height)) = info.coded_size {
                    assert!(width > 0 && height > 0 && width % 16 == 0 && height % 16 == 0);
                }
                if decoder.decode(packet).is_ok() {
                    while let Some(frame) = decoder.next_frame() {
                        joiner.take_frame(view, &frame);
                    }
                }
                screen.join(&mut joiner, view, &[screen.whole()]);
            }
            // Any planes, with any sizes and strides.
            4 | 5 => {
                let mut input = Input(packet);
                let [width, height, y, u, v] = [(); 5].map(|()| usize::from(input.byte()));
                let samples = input.0;
                let plane = |stride: usize| Plane {
                    data: &samples[stride.min(samples.len())..],
                    stride,
                };
                let planes = if kind & 16 == 0 {
                    Planes::I420([y, u, v].map(plane))
                } else {
                    Planes::Nv12([y, u].map(plane))
                };
                let _: Result<(), _> = joiner.set_picture(view, &Picture { planes, width, height });
            }
            6 => {
                let mut input = Input(packet);
                let (width, height) = (usize::from(input.byte()), usize::from(input.byte()));
                let format = if kind & 16 == 0 {
                    PictureFormat::I420
                } else {
                    PictureFormat::Nv12
                };
                if let Some(samples) = joiner.start_picture(view, format, width, height, 1 << 14) {
                    assert_eq!(
                        samples.len(),
                        width * height + 2 * width.div_ceil(2) * height.div_ceil(2)
                    );
                    for (sample, byte) in samples.iter_mut().zip(input.0) {
                        *sample = *byte;
                    }
                }
            }
            _ if kind & 16 != 0 => joiner.reset(),
            _ => {}
        }
        let mut input = Input(packet);
        let areas: Vec<Rect> = (0..kind >> 5).map(|_| area(&mut input)).collect();
        screen.join(&mut joiner, view, &areas);
    }
}
