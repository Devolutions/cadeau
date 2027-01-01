//! Encodes what users do, and draws it again.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use xmf_threads as _;

mod client;
mod join;
mod scenes;

use client::Client;
use scenes::{hash, Desktop, Scene, PIXEL, SCENES};
use xmf_desktop::{
    AuxiliaryPicture, Colors, ConfigError, EncodeError, EncodeOptions, Encoder, EncoderConfig, EntropyCoding,
    MovedRect, Picture, Plane, Planes, Rect, Source, View,
};

pub(crate) const COLORS: [Colors; 3] = [Colors::Yuv420, Colors::Yuv444, Colors::Yuv444V2];
/// Not a multiple of 16 or 32.
const SIZE: [usize; 2] = [360, 200];

pub(crate) fn new_encoder(colors: Colors, size: [usize; 2], change: impl FnOnce(&mut EncoderConfig)) -> Encoder {
    let mut config = EncoderConfig::new(size[0], size[1]);
    config.colors = colors;
    config.bitrate = None;
    change(&mut config);
    Encoder::new(config).unwrap()
}

fn with_changes(desktop: &Desktop) -> EncodeOptions<'_> {
    EncodeOptions {
        changed: Some(&desktop.changed),
        moved: &desktop.moved,
        ..EncodeOptions::default()
    }
}

/// Encodes the same image until the client has the best quality.
fn finish(encoder: &mut Encoder, client: &mut Client, desktop: &Desktop, time: &mut i64) {
    let options = EncodeOptions {
        changed: Some(&[]),
        ..EncodeOptions::default()
    };
    for _ in 0..400 {
        if encoder.is_complete() {
            return;
        }
        *time += 33;
        encoder.encode(desktop.source(), *time, &options).unwrap();
        client.update(encoder);
    }
    panic!("the image never gets the best quality");
}

/// Every kind of setting and hint ends with the right colors.
#[test]
fn the_client_gets_the_image() {
    for (i, scene) in SCENES.into_iter().enumerate() {
        for colors in COLORS {
            for variant in 0..8 {
                let mut encoder = new_encoder(colors, SIZE, |config| match variant {
                    0 => {}
                    1 => config.bitrate = Some(2_000_000),
                    2 => config.auxiliary_picture = AuxiliaryPicture::WhenStill,
                    3 => config.max_areas = Some(1 + i),
                    4 => {
                        config.threads = 4;
                        config.entropy_coding = EntropyCoding::Cabac;
                        config.max_slice_size = Some(1200);
                    }
                    6 => config.auxiliary_picture = AuxiliaryPicture::Never,
                    7 => {
                        config.bitrate = Some(1_000_000);
                        config.auxiliary_picture = AuxiliaryPicture::Never;
                        config.max_areas = Some(4);
                    }
                    _ => {
                        config.bitrate = Some(500_000);
                        config.max_frame_size = Some(1500);
                        config.max_areas = Some(3);
                    }
                });
                let mut client = Client::new(colors, SIZE);
                let mut desktop = Desktop::new(scene, SIZE);
                let mut time = 0;
                encoder.encode(desktop.source(), 0, &EncodeOptions::default()).unwrap();
                client.update(&mut encoder);
                assert!(client.has_key_frame);
                for step in 0..8 {
                    desktop.step();
                    time += 33;
                    if variant >= 6 {
                        let pictures = [AuxiliaryPicture::Together, AuxiliaryPicture::Never];
                        encoder.set_auxiliary_picture(pictures[hash([step, i, variant]) % 2]);
                    }
                    let mut options = with_changes(&desktop);
                    if step % 3 == 1 {
                        options.changed = None;
                        options.moved = &[];
                    }
                    encoder.encode(desktop.source(), time, &options).unwrap();
                    client.update(&mut encoder);
                    assert!(!client.has_key_frame);
                    let limit = encoder.config().max_areas.unwrap_or(usize::MAX);
                    assert!(client.areas.len() <= limit.saturating_mul(client.views.len()));
                }
                if variant >= 6 {
                    encoder.set_auxiliary_picture(AuxiliaryPicture::Never);
                    finish(&mut encoder, &mut client, &desktop, &mut time);
                    let quality = client.quality(&desktop);
                    assert!(quality > 16.0, "{scene:?} {colors:?} {variant}: {quality}");
                    encoder.set_auxiliary_picture(AuxiliaryPicture::Together);
                }
                finish(&mut encoder, &mut client, &desktop, &mut time);
                let quality = client.quality(&desktop);
                let name = format!("{scene:?} {colors:?} {variant}: {quality}");
                let expected = if colors == Colors::Yuv420 { 16.0 } else { 29.0 };
                assert!(quality > expected, "{name}");
                // And nothing is left.
                encoder
                    .encode(desktop.source(), time + 33, &EncodeOptions::default())
                    .unwrap();
                assert!(encoder.next_packet().is_none(), "{name}");
            }
        }
    }
}

/// The colors are there with each image, not only at the end.
#[test]
fn both_pictures_come_together() {
    for colors in [Colors::Yuv444, Colors::Yuv444V2] {
        for scene in SCENES {
            let mut encoder = new_encoder(colors, SIZE, |_| {});
            let (mut client, mut desktop) = (Client::new(colors, SIZE), Desktop::new(scene, SIZE));
            for time in 0..6 {
                encoder
                    .encode(desktop.source(), time * 33, &EncodeOptions::default())
                    .unwrap();
                client.update(&mut encoder);
                assert_eq!(client.views, [View::Main, View::Auxiliary]);
                let quality = client.quality(&desktop);
                assert!(quality > 29.0, "{scene:?} {colors:?}: {quality}");
                desktop.step();
            }
        }
    }
}

/// The auxiliary picture does not look for old colors where the main one has other content.
#[test]
fn a_new_screen_is_smaller_than_a_key_frame() {
    // Large enough to have many different blocks.
    let size = [1024, 800];
    for (colors, most_percent) in [(Colors::Yuv444, 65), (Colors::Yuv444V2, 80)] {
        use AuxiliaryPicture::{Never, Together, WhenStill};
        for (auxiliary_picture, has_pause) in [(Together, false), (WhenStill, false), (Together, true)] {
            let quality = |config: &mut EncoderConfig| {
                (config.min_quantizer, config.max_quantizer, config.bitrate) = (24, 24, None);
                config.auxiliary_picture = auxiliary_picture;
            };
            let mut encoder = new_encoder(colors, size, quality);
            let mut desktop = Desktop::new(Scene::NewScreen, size);
            let size_of_colors = |encoder: &mut Encoder, desktop: &Desktop, start: i64| {
                let mut size = 0;
                for time in [start, start + 200] {
                    encoder
                        .encode(desktop.source(), time, &EncodeOptions::default())
                        .unwrap();
                    while let Some(packet) = encoder.next_packet() {
                        size += packet.data.len() * usize::from(packet.view == View::Auxiliary);
                    }
                }
                size
            };
            size_of_colors(&mut encoder, &desktop, 0);
            desktop.step();
            if has_pause {
                // The encoder remembers what is new until the colors come again.
                encoder.set_auxiliary_picture(Never);
                for time in [400, 600] {
                    assert_eq!(size_of_colors(&mut encoder, &desktop, time), 0);
                    desktop.step();
                }
                assert_eq!(size_of_colors(&mut encoder, &desktop, 800), 0);
                encoder.set_auxiliary_picture(auxiliary_picture);
            }
            let new_size = size_of_colors(&mut encoder, &desktop, 1000);
            let key_size = size_of_colors(&mut new_encoder(colors, size, quality), &desktop, 0);
            assert!(
                new_size > 0 && 100 * new_size < most_percent * key_size,
                "{new_size} {key_size}"
            );
        }
    }
}

#[test]
fn gray_text_needs_one_picture() {
    let mut encoder = new_encoder(Colors::Yuv444V2, SIZE, |_| {});
    let mut client = Client::new(Colors::Yuv444V2, SIZE);
    let mut desktop = Desktop::new(Scene::Typing, SIZE);
    let gray = |seed: usize| move |x: usize, y: usize| [if hash([seed, x / 2, y / 3]) % 4 == 0 { 20 } else { 240 }; 3];
    for time in 0..4 {
        desktop.draw(desktop.whole(), gray(usize::try_from(time).unwrap()));
        encoder
            .encode(desktop.source(), time * 33, &EncodeOptions::default())
            .unwrap();
        client.update(&mut encoder);
        assert_eq!(client.views, [View::Main]);
    }
    assert!(encoder.is_complete() && client.quality(&desktop) > 30.0);

    // Colors that come and go.
    let text = desktop.data.clone();
    let word = Rect {
        x: 100,
        y: 50,
        width: 30,
        height: 14,
    };
    desktop.draw(word, |x, _| [[0, 0, 255], [255, 255, 0]][x % 2]);
    for (time, data) in [(200, desktop.data.clone()), (233, text)] {
        desktop.data = data;
        encoder
            .encode(desktop.source(), time, &EncodeOptions::default())
            .unwrap();
        client.update(&mut encoder);
        assert!(client.quality(&desktop) > 30.0, "{time}");
    }
}

#[test]
fn a_letter_changes_a_small_area() {
    for colors in COLORS {
        let mut encoder = new_encoder(colors, SIZE, |config| {
            config.auxiliary_picture = AuxiliaryPicture::WhenStill
        });
        let (mut client, mut desktop) = (Client::new(colors, SIZE), Desktop::new(Scene::Typing, SIZE));
        let mut time = 0;
        finish(&mut encoder, &mut client, &desktop, &mut time);
        for _ in 0..10 {
            desktop.step();
            time += 33;
            encoder.encode(desktop.source(), time, &with_changes(&desktop)).unwrap();
            client.update(&mut encoder);
            // A small change has its colors at once.
            assert_eq!(
                client.views.contains(&View::Auxiliary),
                colors != Colors::Yuv420 && !client.views.is_empty()
            );
            let pixels: usize = client.areas.iter().map(|area| area.width * area.height).sum();
            assert!(pixels <= client.views.len() * 25 * 256, "{pixels}");
            assert!(client.bytes < 1000, "{}", client.bytes);
        }
    }
}

#[test]
fn colors_can_wait_until_the_screen_is_still() {
    let mut encoder = new_encoder(Colors::Yuv444V2, SIZE, |config| {
        config.auxiliary_picture = AuxiliaryPicture::WhenStill;
    });
    let (mut client, mut desktop) = (
        Client::new(Colors::Yuv444V2, SIZE),
        Desktop::new(Scene::Scrolling, SIZE),
    );
    let mut time = 0;
    finish(&mut encoder, &mut client, &desktop, &mut time);
    for _ in 0..5 {
        desktop.step();
        time += 33;
        encoder.encode(desktop.source(), time, &with_changes(&desktop)).unwrap();
        client.update(&mut encoder);
        // Only what is next to the window gets its colors again.
        let inside = desktop.changed[0];
        let is_inside = |area: &&Rect| {
            (inside.x + 16..inside.x + inside.width - 16).contains(&(area.x + area.width / 2))
                && (inside.y + 16..inside.y + inside.height - 16).contains(&(area.y + area.height / 2))
        };
        assert_eq!(client.areas.iter().filter(is_inside).count(), 1, "{:?}", client.areas);
        assert!(!encoder.is_complete());
    }
    let blurred = client.quality(&desktop);
    let options = EncodeOptions {
        changed: Some(&[]),
        ..EncodeOptions::default()
    };
    encoder.encode(desktop.source(), time + 99, &options).unwrap();
    client.update(&mut encoder);
    assert!(!encoder.is_complete() && client.quality(&desktop) < blurred + 1.0);
    encoder.encode(desktop.source(), time + 100, &options).unwrap();
    client.update(&mut encoder);
    assert!(encoder.is_complete() && client.quality(&desktop) > blurred + 5.0);
}

#[test]
fn a_pause_keeps_the_colors_that_are_there() {
    for colors in [Colors::Yuv444, Colors::Yuv444V2] {
        let mut encoder = new_encoder(colors, SIZE, |_| {});
        let (mut client, mut desktop) = (Client::new(colors, SIZE), Desktop::new(Scene::Video, SIZE));
        let mut time = 0;
        finish(&mut encoder, &mut client, &desktop, &mut time);
        let (best, shown) = (client.quality(&desktop), client.pixels.clone());

        encoder.set_auxiliary_picture(AuxiliaryPicture::Never);
        assert!(encoder.is_complete());
        encoder
            .encode(desktop.source(), time + 33, &EncodeOptions::default())
            .unwrap();
        client.update(&mut encoder);
        assert!(client.views.is_empty() && client.pixels == shown);
        for step in 0..5 {
            desktop.step();
            time += 66;
            encoder.encode(desktop.source(), time, &with_changes(&desktop)).unwrap();
            client.update(&mut encoder);
            assert!(client.views == [View::Main] && !client.has_key_frame, "{step}");
            assert!(encoder.is_complete() && client.quality(&desktop) < best - 1.0);
        }

        // Nothing says that the image changed, but the colors come back.
        encoder.set_auxiliary_picture(AuxiliaryPicture::Together);
        assert!(!encoder.is_complete());
        finish(&mut encoder, &mut client, &desktop, &mut time);
        assert!(client.views == [View::Auxiliary] && !client.has_key_frame);
        assert!(client.quality(&desktop) > best - 1.0);
    }
}

/// The main picture can stay the same when the colors change. A client must not keep the old ones.
#[test]
fn a_pause_removes_old_colors() {
    for colors in [Colors::Yuv444, Colors::Yuv444V2] {
        let mut encoder = new_encoder(colors, SIZE, |_| {});
        let (mut client, mut desktop) = (Client::new(colors, SIZE), Desktop::new(Scene::Typing, SIZE));
        // They have the same brightness.
        let stripes = |first: usize| move |x: usize, _: usize| [[100, 100, 200], [97, 130, 100]][(x + first) % 2];
        desktop.draw(desktop.whole(), stripes(0));
        let mut time = 0;
        finish(&mut encoder, &mut client, &desktop, &mut time);

        encoder.set_auxiliary_picture(AuxiliaryPicture::Never);
        let changed = Rect {
            x: 32,
            y: 32,
            width: 64,
            height: 48,
        };
        desktop.draw(changed, stripes(1));
        let options = EncodeOptions {
            changed: Some(&[changed]),
            ..EncodeOptions::default()
        };
        let old = client.quality(&desktop);
        encoder.encode(desktop.source(), time + 33, &options).unwrap();
        assert!(encoder.is_complete());
        client.update(&mut encoder);
        assert!(client.views == [View::Main] && client.areas == [changed]);
        assert!(client.quality(&desktop) > old + 3.0);

        encoder.set_auxiliary_picture(AuxiliaryPicture::WhenStill);
        finish(&mut encoder, &mut client, &desktop, &mut time);
        assert!(client.quality(&desktop) > 30.0);
    }
}

#[test]
fn a_new_decoder_can_start() {
    for colors in COLORS {
        let mut encoder = new_encoder(colors, SIZE, |_| {});
        let mut desktop = Desktop::new(Scene::Video, SIZE);
        encoder.encode(desktop.source(), 0, &EncodeOptions::default()).unwrap();
        // The packets are lost. Nothing says that the image changed, but the client needs all of it.
        for (time, options) in [
            (33, EncodeOptions::default()),
            (
                66,
                EncodeOptions {
                    key_frame: true,
                    changed: Some(&[]),
                    ..EncodeOptions::default()
                },
            ),
        ] {
            desktop.step();
            encoder.encode(desktop.source(), time, &options).unwrap();
            let mut client = Client::new(colors, SIZE);
            client.update(&mut encoder);
            assert!(client.has_key_frame && encoder.is_complete());
            assert!(client.quality(&desktop) > if colors == Colors::Yuv420 { 16.0 } else { 29.0 });
        }
        // A part of the packets is lost.
        if colors != Colors::Yuv420 {
            desktop.step();
            encoder.encode(desktop.source(), 99, &EncodeOptions::default()).unwrap();
            assert!(!encoder.next_packet().unwrap().is_key_frame);
            encoder
                .encode(desktop.source(), 133, &EncodeOptions::default())
                .unwrap();
            assert!(encoder.next_packet().unwrap().is_key_frame);
        }

        // In parts for 4:2:0, and as a key frame otherwise.
        let mut encoder = new_encoder(colors, SIZE, |_| {});
        let mut client = Client::new(colors, SIZE);
        for time in 0..40 {
            let options = EncodeOptions {
                refresh: time == 3,
                ..EncodeOptions::default()
            };
            desktop.step();
            encoder.encode(desktop.source(), time * 33, &options).unwrap();
            if time == 3 {
                client = Client::new(colors, SIZE);
                client.starts_late = colors == Colors::Yuv420;
            }
            client.update(&mut encoder);
            assert_eq!(client.has_key_frame, time == 0 || time == 3 && colors != Colors::Yuv420);
        }
        assert!(!client.starts_late);
        assert!(client.quality(&desktop) > if colors == Colors::Yuv420 { 16.0 } else { 29.0 });
    }
}

/// The planes of a picture that the caller makes.
struct Made {
    size: [usize; 2],
    planes: [Vec<u8>; 3],
    pairs: Vec<u8>,
}

impl Made {
    fn new(desktop: &Desktop, size: [usize; 2], colors: Colors) -> [Self; 2] {
        use xmf_color::{bgra_to_avc444, Avc444Layout, Avc444Mut, PlaneMut, Size, Threads, Yuv420Mut};
        let [width, height] = size.map(|len| len.next_multiple_of(32));
        let mut planes = [0; 2].map(|_| [1, 4, 4].map(|part| vec![0; width * height / part]));
        let [main, auxiliary] = &mut planes;
        fn view(planes: &mut [Vec<u8>; 3], width: usize) -> Yuv420Mut<'_> {
            let [y, u, v] = planes;
            let plane = |data, stride| PlaneMut { data, stride };
            Yuv420Mut {
                y: plane(y, width),
                u: plane(u, width / 2),
                v: plane(v, width / 2),
            }
        }
        let mut views = Avc444Mut {
            main: Some(view(main, width)),
            auxiliary: Some(view(auxiliary, width)),
            size: Size { width, height },
            layout: if colors == Colors::Yuv444V2 {
                Avc444Layout::V2
            } else {
                Avc444Layout::V1
            },
        };
        let source = desktop.source();
        let pixels = Plane {
            data: source.data,
            stride: source.stride,
        };
        let image = Size {
            width: source.width,
            height: source.height,
        };
        bgra_to_avc444(pixels, image, &mut views, &[desktop.whole()], Threads::NONE).unwrap();
        planes.map(|planes| {
            let pairs = planes[1].iter().zip(&planes[2]).flat_map(|(&u, &v)| [u, v]);
            Self {
                size: [width, height],
                pairs: pairs.collect(),
                planes,
            }
        })
    }

    fn picture(&self, is_nv12: bool, size: (usize, usize)) -> Picture<'_> {
        let stride = self.size[0];
        let plane = |data, stride| Plane { data, stride };
        let [y, u, v] = &self.planes;
        Picture {
            planes: if is_nv12 {
                Planes::Nv12([plane(y, stride), plane(&self.pairs, stride)])
            } else {
                Planes::I420([plane(y, stride), plane(u, stride / 2), plane(v, stride / 2)])
            },
            width: size.0,
            height: size.1,
        }
    }
}

#[test]
fn the_caller_can_make_the_pictures() {
    for colors in COLORS {
        let mut encoders = [0; 3].map(|_| new_encoder(colors, SIZE, |_| {}));
        let mut clients = [0; 3].map(|_| Client::new(colors, SIZE));
        let mut desktop = Desktop::new(Scene::MovingWindow, SIZE);
        for time in 0..5 {
            desktop.step();
            let made = Made::new(&desktop, SIZE, colors);
            for (i, (encoder, client)) in encoders.iter_mut().zip(&mut clients).enumerate() {
                let options = EncodeOptions::default();
                if i == 2 {
                    encoder.encode(desktop.source(), time * 33, &options).unwrap();
                } else {
                    let size = encoder.picture_size();
                    let pictures = made.iter().map(|made| made.picture(i == 1, size));
                    for (view, picture) in [View::Main, View::Auxiliary].into_iter().zip(pictures) {
                        if view == View::Main || colors != Colors::Yuv420 {
                            encoder.encode_picture(view, &picture, time * 33, &options).unwrap();
                        }
                    }
                }
                client.update(encoder);
            }
            assert!(clients[0].pixels == clients[1].pixels && clients[0].bytes == clients[1].bytes);
            assert!(clients[0].quality(&desktop) > clients[2].quality(&desktop) - 0.5);
            assert!(encoders[0].is_complete());
        }
        // An image in BGRA can follow.
        desktop.step();
        encoders[0]
            .encode(desktop.source(), 999, &EncodeOptions::default())
            .unwrap();
        clients[0].update(&mut encoders[0]);
        assert!(!clients[0].has_key_frame && encoders[0].is_complete());
        assert!(clients[0].quality(&desktop) > if colors == Colors::Yuv420 { 16.0 } else { 29.0 });
    }
}

#[test]
fn the_wrong_pictures_are_refused() {
    let desktop = Desktop::new(Scene::Typing, SIZE);
    for colors in COLORS {
        let made = Made::new(&desktop, SIZE, colors);
        let options = EncodeOptions::default();
        let mut encoder = new_encoder(colors, SIZE, |_| {});
        let (width, height) = encoder.picture_size();
        let good = made[0].picture(false, (width, height));
        let result = encoder.encode_picture(View::Auxiliary, &good, 0, &options);
        assert_eq!(result, Err(EncodeError::MissingMainPicture));
        for size in [
            (width - 1, height),
            (width, height + 16),
            (0, 0),
            (usize::MAX, usize::MAX),
        ] {
            let result = encoder.encode_picture(View::Main, &made[0].picture(true, size), 0, &options);
            assert_eq!(result, Err(EncodeError::InvalidSource));
        }
        let mut short = good;
        let Planes::I420(planes) = &mut short.planes else {
            unreachable!("it has this format")
        };
        planes[2].data = &planes[2].data[..50];
        let result = encoder.encode_picture(View::Main, &short, 0, &options);
        assert_eq!(result, Err(EncodeError::InvalidSource));
        // Only 4:2:0 can have the size of the image.
        let small = made[0].picture(false, (SIZE[0], SIZE[1]));
        let result = encoder.encode_picture(View::Main, &small, 0, &options);
        assert_eq!(result.is_ok(), colors == Colors::Yuv420);

        let source = desktop.source();
        for wrong in [
            Source { width: 5, ..source },
            Source { stride: 9, ..source },
            Source {
                data: &source.data[1..],
                ..source
            },
            Source {
                stride: usize::MAX,
                ..source
            },
        ] {
            assert_eq!(encoder.encode(wrong, 0, &options), Err(EncodeError::InvalidSource));
        }
    }
}

#[test]
fn every_size_works() {
    for (i, size) in [[1, 1], [2, 3], [17, 5], [33, 31], [64, 48], [50, 97]]
        .into_iter()
        .enumerate()
    {
        for colors in COLORS {
            for cropping in [false, true] {
                let mut config = EncoderConfig::new(size[0], size[1]);
                config.colors = colors;
                config.cropping = cropping;
                config.bitrate = None;
                let encoder = Encoder::new(config);
                if cropping && (colors != Colors::Yuv420 || size.iter().any(|&len| len < 15)) {
                    assert_eq!(encoder.unwrap_err(), ConfigError::Size);
                    continue;
                }
                let (mut encoder, mut client) = (encoder.unwrap(), Client::new(colors, size));
                let mut desktop = Desktop::new(Scene::Typing, size);
                for seed in 0..3 {
                    desktop.draw(desktop.whole(), |x, y| {
                        [0, 1, 2].map(|channel| [0, 255][hash([seed + i, x / 8 + channel, y / 8]) % 2])
                    });
                    let time = i64::try_from(seed).unwrap() * 33;
                    encoder
                        .encode(desktop.source(), time, &EncodeOptions::default())
                        .unwrap();
                    client.update(&mut encoder);
                    let quality = client.quality(&desktop);
                    assert!(quality > 24.0, "{size:?} {colors:?} {cropping}: {quality}");
                }
            }
        }
    }
}

/// Hints with any numbers do no harm, and the image is right once the caller tells the truth.
#[test]
fn the_hints_can_be_wrong() {
    for colors in COLORS {
        let mut encoder = new_encoder(colors, SIZE, |_| {});
        let (mut client, mut desktop) = (Client::new(colors, SIZE), Desktop::new(Scene::MovingWindow, SIZE));
        let values = [0, 1, 7, 16, 100, 359, 1 << 20, usize::MAX];
        let value = |seed: usize, i: usize| values[hash([seed, i, 0]) % values.len()];
        for seed in 0..30 {
            desktop.step();
            let rect = |i: usize| Rect {
                x: value(seed, i),
                y: value(seed, i + 1),
                width: value(seed, i + 2),
                height: value(seed, i + 3),
            };
            let changed = [rect(0), rect(4)];
            let moved = [8, 14].map(|i| MovedRect {
                from: [value(seed, i), value(seed, i + 1)],
                to: rect(i + 2),
            });
            let options = EncodeOptions {
                changed: Some(&changed),
                moved: &moved[..seed % 3],
                ..EncodeOptions::default()
            };
            let time = i64::try_from(seed).unwrap() * 33;
            encoder.encode(desktop.source(), time, &options).unwrap();
            client.update(&mut encoder);
        }
        encoder
            .encode(desktop.source(), 2000, &EncodeOptions::default())
            .unwrap();
        client.update(&mut encoder);
        assert!(client.quality(&desktop) > if colors == Colors::Yuv420 { 16.0 } else { 29.0 });
    }
}

#[test]
fn the_settings_can_change() {
    let mut encoder = new_encoder(Colors::Yuv444V2, SIZE, |config| config.min_quantizer = 40);
    let (mut client, mut desktop) = (
        Client::new(Colors::Yuv444V2, SIZE),
        Desktop::new(Scene::NewScreen, SIZE),
    );
    let mut time = 0;
    finish(&mut encoder, &mut client, &desktop, &mut time);
    let low = client.quality(&desktop);
    encoder.set_quality(20, 30).unwrap();
    finish(&mut encoder, &mut client, &desktop, &mut time);
    assert!(client.quality(&desktop) > low + 3.0);

    encoder.set_rate(Some(1_000_000), 30.0, Some(4000)).unwrap();
    for _ in 0..5 {
        desktop.step();
        time += 33;
        encoder.encode(desktop.source(), time, &with_changes(&desktop)).unwrap();
        client.update(&mut encoder);
        assert!(!client.has_key_frame && client.bytes <= 8000);
    }
    assert!(encoder.set_rate(Some(1), 30.0, None).is_err() && encoder.set_rate(None, 0.0, None).is_err());
    assert!(encoder.set_quality(30, 20).is_err() && encoder.set_quality(20, 60).is_err());
    assert_eq!(encoder.config().bitrate, Some(1_000_000));
    for (width, height) in [(0, 9), (9, 0), (1 << 20, 9), (usize::MAX, usize::MAX)] {
        assert_eq!(
            Encoder::new(EncoderConfig::new(width, height)).unwrap_err(),
            ConfigError::Size
        );
    }
    assert!(desktop.data.len() == SIZE[0] * SIZE[1] * PIXEL);
}
