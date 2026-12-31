//! Decoding messages, and drawing them.

use crate::server::{region, split, split_with, Picture, ViewEncoder, BYTES_PER_PIXEL};
use xmf_rdp::{Client, ClientConfig, ClientError, Codec, MainChroma, Message, ParseError, Rect, Region, Surface};

const WIDTH: usize = 96;
const HEIGHT: usize = 64;
const FULL: [Codec; 2] = [Codec::Avc444, Codec::Avc444V2];

/// A quantizer with little loss.
const FINE: u8 = 4;

struct Screen {
    width: usize,
    height: usize,
    stride: usize,
    pixels: Vec<u8>,
}

impl Screen {
    /// A screen with a color that no picture has, and bytes between the rows.
    fn new(width: usize, height: usize) -> Self {
        let stride = width * BYTES_PER_PIXEL + 12;
        Self {
            width,
            height,
            stride,
            pixels: vec![77; stride * height],
        }
    }

    fn surface(&mut self) -> Surface<'_> {
        Surface {
            data: &mut self.pixels,
            stride: self.stride,
            width: self.width,
            height: self.height,
        }
    }

    fn pixel(&self, x: usize, y: usize) -> &[u8] {
        &self.pixels[y * self.stride + x * BYTES_PER_PIXEL..][..BYTES_PER_PIXEL]
    }

    /// Whether a part of the screen shows the picture with the color of each pixel, except for the compression.
    fn has_full_chroma(&self, picture: &Picture, rect: Rect) -> bool {
        let rows = rect.y..rect.y + rect.height;
        let pixels = rows.flat_map(|y| (rect.x..rect.x + rect.width).map(move |x| (x, y)));
        let mut is_same = true;
        for (x, y) in pixels {
            // The client keeps the average of U and V if it is less than 30 away. This changes blue by up to 55.
            let limit = if x % 2 == 0 && y % 2 == 0 { 65 } else { 25 };
            let channels = self.pixel(x, y).iter().zip(picture.pixel(x, y));
            is_same &= channels.into_iter().all(|(a, b)| a.abs_diff(*b) < limit);
        }
        is_same
    }

    /// Whether nothing was drawn outside of the rectangles.
    fn is_only_drawn_in(&self, rects: &[Rect]) -> bool {
        self.pixels.iter().enumerate().all(|(i, &byte)| {
            let (x, y) = (i % self.stride / BYTES_PER_PIXEL, i / self.stride);
            let is_inside = |rect: &Rect| {
                x < self.width
                    && (rect.x..rect.x + rect.width).contains(&x)
                    && (rect.y..rect.y + rect.height).contains(&y)
            };
            byte == 77 || rects.iter().any(is_inside)
        })
    }
}

fn whole() -> Region {
    region(0, 0, WIDTH, HEIGHT)
}

fn main_message(codec: Codec, regions: &[Region], stream: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    Message::write_main(codec, regions, stream, &mut message).unwrap();
    message
}

fn auxiliary_message(codec: Codec, regions: &[Region], stream: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    Message::write_auxiliary(codec, regions, stream, &mut message).unwrap();
    message
}

#[test]
fn full_chroma_keeps_colored_text() {
    let picture = Picture::text(WIDTH, HEIGHT, 0);
    for codec in FULL {
        let views = split(&picture, codec);
        let mut encoder = ViewEncoder::new(WIDTH, HEIGHT, FINE);
        let [main, auxiliary] = views.map(|view| encoder.encode(&view));

        // The auxiliary view comes later.
        let (mut client, mut screen) = (Client::default(), Screen::new(WIDTH, HEIGHT));
        let message = main_message(codec, &[whole()], &main);
        let drawn = client.decode(codec, &message, screen.surface()).unwrap();
        assert_eq!(drawn, [whole().rect]);
        assert!(!screen.has_full_chroma(&picture, whole().rect), "{codec:?}");
        let message = auxiliary_message(codec, &[whole()], &auxiliary);
        client.decode(codec, &message, screen.surface()).unwrap();
        assert!(screen.has_full_chroma(&picture, whole().rect), "{codec:?}");

        // Both views come together.
        let (mut client, mut other) = (Client::default(), Screen::new(WIDTH, HEIGHT));
        let mut message = Vec::new();
        Message::write_both(codec, (&[whole()], &main), (&[whole()], &auxiliary), &mut message).unwrap();
        client.decode(codec, &message, other.surface()).unwrap();
        assert!(other.pixels == screen.pixels);
        assert!(other.is_only_drawn_in(&[whole().rect]));
    }
}

/// Some servers do not average U and V. The client finds it.
#[test]
fn the_first_pixel_can_be_in_the_main_view() {
    let picture = Picture::text(WIDTH, HEIGHT, 0);
    // The client keeps the average if it is less than 30 away, so that only the first way is nearly exact.
    for codec in FULL {
        for sent in [MainChroma::Average, MainChroma::First] {
            let mut encoder = ViewEncoder::new(WIDTH, HEIGHT, FINE);
            let [main, auxiliary] = split_with(&picture, codec, sent).map(|view| encoder.encode(&view));
            let mut message = Vec::new();
            Message::write_both(codec, (&[whole()], &main), (&[whole()], &auxiliary), &mut message).unwrap();
            let draw = |main_chroma| {
                let mut config = ClientConfig::default();
                config.main_chroma = main_chroma;
                let mut screen = Screen::new(WIDTH, HEIGHT);
                Client::new(config).decode(codec, &message, screen.surface()).unwrap();
                screen
            };
            let wrong = if sent == MainChroma::First {
                MainChroma::Average
            } else {
                MainChroma::First
            };
            assert!(draw(sent).has_full_chroma(&picture, whole().rect), "{codec:?} {sent:?}");
            assert!(
                !draw(wrong).has_full_chroma(&picture, whole().rect),
                "{codec:?} {sent:?}"
            );
            assert!(
                draw(MainChroma::Detect).pixels == draw(sent).pixels,
                "{codec:?} {sent:?}"
            );
        }
    }
}

#[test]
fn only_the_regions_are_drawn() {
    let picture = Picture::text(WIDTH, HEIGHT, 3);
    let rects = [region(16, 16, 16, 16), region(40, 0, 7, 5), region(33, 21, 30, 40)];
    let expected = rects.map(|region| region.rect);
    for codec in FULL {
        let mut encoder = ViewEncoder::new(WIDTH, HEIGHT, FINE);
        let [main, auxiliary] = split(&picture, codec).map(|view| encoder.encode(&view));
        let (mut client, mut screen) = (Client::default(), Screen::new(WIDTH, HEIGHT));
        let mut message = Vec::new();
        // The last region only has the main view.
        Message::write_both(codec, (&rects, &main), (&rects[..2], &auxiliary), &mut message).unwrap();
        let drawn = client.decode(codec, &message, screen.surface()).unwrap();
        assert_eq!(drawn, [&expected[..], &expected[..2]].concat());
        assert!(screen.is_only_drawn_in(&expected));
        for (rect, is_full) in expected.into_iter().zip([true, true, false]) {
            assert_eq!(screen.has_full_chroma(&picture, rect), is_full, "{codec:?} {rect:?}");
        }
    }
}

#[test]
fn pictures_can_follow_each_other_in_any_order_of_views() {
    for codec in FULL {
        let mut encoder = ViewEncoder::new(WIDTH, HEIGHT, FINE);
        let (mut client, mut screen) = (Client::default(), Screen::new(WIDTH, HEIGHT));
        for seed in 0..6 {
            let picture = Picture::text(WIDTH, HEIGHT, seed);
            let [main, auxiliary] = split(&picture, codec);
            let message = main_message(codec, &[whole()], &encoder.encode(&main));
            client.decode(codec, &message, screen.surface()).unwrap();
            if seed % 3 != 1 {
                let message = auxiliary_message(codec, &[whole()], &encoder.encode(&auxiliary));
                client.decode(codec, &message, screen.surface()).unwrap();
                assert!(screen.has_full_chroma(&picture, whole().rect), "{codec:?} {seed}");
            }
        }
    }
}

#[test]
fn surfaces_can_be_smaller_than_the_pictures_and_change_their_size() {
    let mut client = Client::default();
    for (width, height, visible) in [(96, 64, (90, 50)), (32, 48, (31, 33)), (160, 96, (160, 96))] {
        let picture = Picture::text(width, height, 0);
        let mut encoder = ViewEncoder::new(width, height, FINE);
        let [main, auxiliary] = split(&picture, Codec::Avc444V2).map(|view| encoder.encode(&view));
        let mut screen = Screen::new(visible.0, visible.1);
        // The regions of the first message end at the picture, and those of the second one at the surface.
        let message = main_message(Codec::Avc444V2, &[region(0, 0, width, height)], &main);
        let drawn = client.decode(Codec::Avc444V2, &message, screen.surface()).unwrap();
        let visible = region(0, 0, visible.0, visible.1);
        assert_eq!(drawn, [visible.rect]);
        let message = auxiliary_message(Codec::Avc444V2, &[visible], &auxiliary);
        client.decode(Codec::Avc444V2, &message, screen.surface()).unwrap();
        assert!(screen.has_full_chroma(&picture, visible.rect));
        assert!(screen.is_only_drawn_in(&[visible.rect]));
    }
}

#[test]
fn nothing_is_drawn_without_a_picture_or_a_region() {
    let picture = Picture::text(WIDTH, HEIGHT, 0);
    let mut encoder = ViewEncoder::new(WIDTH, HEIGHT, FINE);
    let [main, _] = split(&picture, Codec::Avc444);
    let (mut client, mut screen) = (Client::default(), Screen::new(WIDTH, HEIGHT));
    let empty = main_message(Codec::Avc420, &[whole()], &[]);
    assert_eq!(client.decode(Codec::Avc420, &empty, screen.surface()), Ok(&[][..]));

    let regions = [
        region(0, 0, 0, 0),
        region(WIDTH, 0, 16, 16),
        region(0, HEIGHT + 100, 16, 16),
    ];
    let message = main_message(Codec::Avc420, &regions, &encoder.encode(&main));
    assert_eq!(client.decode(Codec::Avc420, &message, screen.surface()), Ok(&[][..]));
    assert!(screen.is_only_drawn_in(&[]));

    // The next picture depends on the one that was not shown.
    let message = main_message(Codec::Avc420, &[whole()], &encoder.encode(&main));
    assert_eq!(
        client.decode(Codec::Avc420, &message, screen.surface()),
        Ok(&[whole().rect][..])
    );
}

#[test]
fn errors_change_nothing_and_need_a_key_frame() {
    let codec = Codec::Avc444;
    let picture = Picture::text(WIDTH, HEIGHT, 0);
    let views = split(&picture, codec);
    let mut encoder = ViewEncoder::new(WIDTH, HEIGHT, FINE);
    let [key, auxiliary] = views.map(|view| encoder.encode(&view));
    let good = main_message(codec, &[whole()], &key);
    let tall = region(0, 0, 16, HEIGHT + 16);

    let mut small = Screen::new(WIDTH, HEIGHT + 16);
    let mut client = Client::default();
    let message = main_message(codec, &[whole(), tall], &key);
    let error = client.decode(codec, &message, small.surface()).unwrap_err();
    assert_eq!(error, ClientError::RegionOutsidePicture { rect: tall.rect });
    assert!(small.is_only_drawn_in(&[]));

    let mut both = Vec::new();
    Message::write_both(codec, (&[whole()], &key), (&[whole()], &auxiliary[..20]), &mut both).unwrap();
    let too_many = vec![whole(); 5];
    let bad = [
        Vec::new(),
        both,
        main_message(codec, &[whole()], &[0, 0, 1, 0x65, 0xFF, 0xFF]),
        main_message(codec, &too_many, &key),
    ];
    for message in bad {
        let (mut client, mut screen) = (Client::default(), Screen::new(WIDTH, HEIGHT));
        client.decode(codec, &good, screen.surface()).unwrap();
        let before = screen.pixels.clone();
        let error = client.decode(codec, &message, screen.surface()).unwrap_err();
        assert!(error.needs_key_frame());
        assert!(screen.pixels == before, "{error:?}");
        let next = auxiliary_message(codec, &[whole()], &auxiliary);
        assert!(client.decode(codec, &next, screen.surface()).is_err());
        assert!(client.decode(codec, &good, screen.surface()).is_ok());
    }

    let mut client = Client::default();
    let mut screen = Screen::new(WIDTH, HEIGHT);
    let message = auxiliary_message(codec, &[whole()], &key);
    let error = client.decode(codec, &message, screen.surface()).unwrap_err();
    assert_eq!(error, ClientError::MissingMainView);
    let error = client.decode(codec, &[1, 0], screen.surface()).unwrap_err();
    assert_eq!(error, ClientError::Parse(ParseError::Truncated));
}

#[test]
fn a_surface_that_is_too_small_can_be_corrected() {
    let picture = Picture::text(WIDTH, HEIGHT, 0);
    let mut encoder = ViewEncoder::new(WIDTH, HEIGHT, FINE);
    let [main, _] = split(&picture, Codec::Avc444);
    let mut messages = (0..2).map(|_| main_message(Codec::Avc420, &[whole()], &encoder.encode(&main)));
    let (mut client, mut screen) = (Client::default(), Screen::new(WIDTH, HEIGHT));
    client
        .decode(Codec::Avc420, &messages.next().unwrap(), screen.surface())
        .unwrap();
    let second = messages.next().unwrap();
    let mut data = vec![0; WIDTH * HEIGHT * BYTES_PER_PIXEL - 1];
    for (stride, width) in [
        (WIDTH * BYTES_PER_PIXEL, WIDTH),
        (WIDTH, WIDTH),
        (usize::MAX, usize::MAX),
    ] {
        let surface = Surface {
            data: &mut data,
            stride,
            width,
            height: HEIGHT,
        };
        let error = client.decode(Codec::Avc420, &second, surface).unwrap_err();
        assert_eq!(error, ClientError::InvalidSurface);
        assert!(!error.needs_key_frame());
    }
    client.decode(Codec::Avc420, &second, screen.surface()).unwrap();
}

#[test]
fn large_pictures_are_refused() {
    let picture = Picture::text(WIDTH, HEIGHT, 0);
    let [main, _] = split(&picture, Codec::Avc444);
    let message = main_message(
        Codec::Avc420,
        &[whole()],
        &ViewEncoder::new(WIDTH, HEIGHT, FINE).encode(&main),
    );
    let mut screen = Screen::new(WIDTH, HEIGHT);
    let mut config = ClientConfig::default();
    config.max_pixels = (WIDTH * HEIGHT) as u64 - 1;
    let error = Client::new(config)
        .decode(Codec::Avc420, &message, screen.surface())
        .unwrap_err();
    assert!(matches!(error, ClientError::Decode(_)));
}
