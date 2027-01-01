//! Encodes scenes of a desktop, and decodes them.

use super::*;
use crate::encoder::config::EntropyCoding;
use crate::encoder::image::ImagePlane;
use crate::{Decoder, DecoderConfig};

#[path = "../../../../tests/desktop/scenes.rs"]
mod scenes;

use scenes::{Desktop, Scene, SCENES};

const SIZE: [usize; 2] = [640, 368];

fn image(desktop: &Desktop) -> Image<'_> {
    let [y, cb, cr] = &desktop.planes;
    let plane = |data, stride| ImagePlane { data, stride };
    let half = desktop.width / 2;
    Image::new(
        desktop.width as u32,
        desktop.height as u32,
        [plane(y, desktop.width), plane(cb, half), plane(cr, half)],
    )
    .expect("the planes are large enough")
}

fn config() -> DesktopConfig {
    DesktopConfig {
        bitrate: 6_000_000,
        ..DesktopConfig::new(SIZE[0] as u32, SIZE[1] as u32)
    }
}

/// Everything that can be combined.
fn configs() -> Vec<DesktopConfig> {
    let mut configs = Vec::new();
    for entropy_coding in [EntropyCoding::Cavlc, EntropyCoding::Cabac] {
        for threads in [1, 3] {
            for max_slice_size in [None, Some(1200)] {
                configs.push(DesktopConfig {
                    entropy_coding,
                    threads,
                    max_slice_size,
                    ..config()
                });
            }
        }
    }
    configs
}

/// Encodes and decodes a stream.
struct Session {
    encoder: DesktopEncoder,
    decoder: Decoder,
    /// Sizes of the packets, or 0.
    sizes: Vec<usize>,
    time: i64,
}

impl Session {
    fn new(config: DesktopConfig) -> Self {
        Session {
            encoder: DesktopEncoder::new(config).expect("the settings are right"),
            decoder: Decoder::new(DecoderConfig {
                low_delay: true,
                ..DecoderConfig::default()
            }),
            sizes: Vec::new(),
            time: 0,
        }
    }

    /// Encodes an image, and checks that the decoder has what the encoder expects. Returns whether there was a packet.
    fn encode(&mut self, desktop: &Desktop, options: &FrameOptions<'_>) -> bool {
        self.time += 33;
        let max_slice_size = self.encoder.config.max_slice_size;
        let packet = self
            .encoder
            .encode(&image(desktop), self.time, options)
            .expect("the frame can be encoded");
        let Some(packet) = packet else {
            self.sizes.push(0);
            return false;
        };
        self.sizes.push(packet.data.len());
        if let Some(max_slice_size) = max_slice_size {
            let mut starts: Vec<usize> = (0..packet.data.len())
                .filter(|&at| packet.data[at..].starts_with(&[0, 0, 0, 1]))
                .collect();
            starts.push(packet.data.len());
            let largest = starts.windows(2).map(|pair| pair[1] - pair[0]).max();
            assert!(largest <= Some(max_slice_size), "{largest:?}");
        }
        self.decoder.decode(packet.data).expect("the packet is right");
        let frame = self.decoder.next_frame().expect("the frame does not wait");
        assert!(self.decoder.next_frame().is_none());
        let view = usize::from(options.view == View::Auxiliary && self.encoder.config.two_views);
        let state = &self.encoder.views[view];
        let expected = &state.pictures[state.last].decoded;
        for (p, plane) in frame.planes().iter().enumerate() {
            let expected = &expected.planes[p];
            for (y, row) in plane.rows().enumerate() {
                let expected = &expected.samples()[expected.position(0, y)..][..row.len()];
                if row != expected {
                    let x = row.iter().zip(expected).position(|(a, b)| a != b);
                    panic!("frame {}, plane {p}, column {x:?}, row {y}", self.sizes.len());
                }
            }
        }
        true
    }

    /// Mean squared error of the luma of the last frame of a view.
    fn error(&self, desktop: &Desktop, view: usize) -> f64 {
        let state = &self.encoder.views[view];
        let plane = &state.pictures[state.last].decoded.planes[0];
        let mut sum = 0;
        for (y, row) in desktop.planes[0].chunks_exact(desktop.width).enumerate() {
            let decoded = &plane.samples()[plane.position(0, y)..];
            for (a, b) in row.iter().zip(decoded) {
                sum += u64::from(a.abs_diff(*b)).pow(2);
            }
        }
        sum as f64 / desktop.planes[0].len() as f64
    }
}

fn hints(desktop: &Desktop) -> (Vec<Area>, Vec<MovedArea>) {
    let area = |[left, top, width, height]: scenes::Area| Area {
        left: left as u32,
        top: top as u32,
        width: width as u32,
        height: height as u32,
    };
    let changed = desktop.changed.iter().map(|&changed| area(changed)).collect();
    let moved = desktop.moved.iter().map(|&(from, to)| MovedArea {
        from: from.map(|value| value as u32),
        to: area(to),
    });
    (changed, moved.collect())
}

#[test]
fn the_decoder_has_the_same_pictures() {
    for config in configs() {
        for scene in SCENES {
            for with_hints in [false, true] {
                let mut session = Session::new(config.clone());
                let mut desktop = Desktop::new(scene, SIZE);
                session.encode(&desktop, &FrameOptions::default());
                for _ in 0..12 {
                    desktop.step();
                    let (changed, moved) = hints(&desktop);
                    let options = FrameOptions {
                        changed: with_hints.then_some(&changed[..]),
                        moved: if with_hints { &moved } else { &[] },
                        ..FrameOptions::default()
                    };
                    session.encode(&desktop, &options);
                }
            }
        }
    }
}

#[test]
fn two_views_do_not_depend_on_each_other() {
    for config in configs() {
        let mut session = Session::new(DesktopConfig {
            two_views: true,
            ..config
        });
        // The contents have nothing in common.
        let mut desktops = [Desktop::new(Scene::Typing, SIZE), Desktop::new(Scene::Video, SIZE)];
        for frame in 0..24 {
            for (desktop, view) in desktops.iter_mut().zip([View::Main, View::Auxiliary]) {
                // Sometimes only one of them changes.
                if frame % 5 == 3 && view == View::Auxiliary || frame % 7 == 4 && view == View::Main {
                    continue;
                }
                if frame > 0 {
                    desktop.step();
                }
                let options = FrameOptions {
                    view,
                    // The other view comes first after one of the key frames.
                    key_frame: frame == 9 && view == View::Main || frame == 15 && view == View::Auxiliary,
                    ..FrameOptions::default()
                };
                assert!(session.encode(desktop, &options));
            }
        }
        // Small changes stay small.
        let large = session.sizes.iter().filter(|&&size| size > 5000).count();
        assert!(large <= 10, "{:?}", session.sizes);
    }
}

#[test]
fn a_decoder_can_start_at_a_refresh() {
    for config in configs() {
        for scene in SCENES {
            let mut session = Session::new(DesktopConfig {
                refresh_frames: 6,
                ..config.clone()
            });
            let mut desktop = Desktop::new(scene, SIZE);
            for _ in 0..4 {
                session.encode(&desktop, &FrameOptions::default());
                desktop.step();
            }
            let mut late = Decoder::default();
            for frame in 0..9 {
                let options = FrameOptions {
                    refresh: frame == 0,
                    ..FrameOptions::default()
                };
                let has_packet = session.encode(&desktop, &options);
                assert!(has_packet || frame >= 6);
                if has_packet {
                    late.decode(&session.encoder.packet).expect("the packet is right");
                    // The first frames are not complete.
                    let decoded = late.next_frame();
                    assert_eq!(decoded.is_some(), frame >= 5);
                    if let Some(decoded) = decoded {
                        let state = &session.encoder.views[0];
                        let expected = &state.pictures[state.last].decoded;
                        for (p, plane) in decoded.planes().iter().enumerate() {
                            let expected = &expected.planes[p];
                            for (y, row) in plane.rows().enumerate() {
                                let expected = &expected.samples()[expected.position(0, y)..][..row.len()];
                                assert!(row == expected, "{scene:?}, frame {frame}, plane {p}, row {y}");
                            }
                        }
                    }
                }
                desktop.step();
            }
        }
    }
}

#[test]
fn frames_have_a_limited_size() {
    for config in configs() {
        for scene in SCENES {
            let mut session = Session::new(DesktopConfig {
                max_frame_size: Some(5000),
                bitrate: 1_500_000,
                ..config.clone()
            });
            let mut desktop = Desktop::new(scene, SIZE);
            for _ in 0..10 {
                desktop.step();
                session.encode(&desktop, &FrameOptions::default());
            }
            let largest = session.sizes.iter().max();
            assert!(largest <= Some(&5000), "{scene:?} {largest:?}");
        }
    }
}

#[test]
fn a_still_picture_gets_the_best_quality() {
    for config in configs() {
        let mut session = Session::new(DesktopConfig {
            bitrate: 1_500_000,
            max_frame_size: Some(6000),
            ..config
        });
        let desktop = Desktop::new(Scene::MovingWindow, SIZE);
        let mut count = 0;
        while session.encode(&desktop, &FrameOptions::default()) {
            count += 1;
            assert!(count < 60);
        }
        let error = session.error(&desktop, 0);
        assert!(count > 2 && error < 2.5, "{count} {error}");
    }
}

/// Largest difference between a sample of the image and of the decoder.
fn largest_difference(session: &Session, image: &Desktop) -> u8 {
    let state = &session.encoder.views[0];
    let plane = &state.pictures[state.last].decoded.planes[0];
    let rows = image.planes[0].chunks_exact(image.width).enumerate();
    let differences = rows.flat_map(|(y, row)| {
        let decoded = &plane.samples()[plane.position(0, y)..];
        row.iter().zip(decoded).map(|(a, b)| a.abs_diff(*b))
    });
    differences.max().unwrap_or(0)
}

#[test]
fn what_the_filter_blurs_becomes_sharp_again() {
    // Samples that the strong filter changes a lot: a gentle slope next to the edge, then a step.
    let sample = |x: usize, y: usize| match (x % 16, y / 4 % 2) {
        (0..=2, _) => 100,
        (3..=7, 0) => 220,
        (3..=7, _) => 10,
        _ => 101,
    };
    let mut desktop = Desktop::new(Scene::Typing, SIZE);
    for (at, value) in desktop.planes[0].iter_mut().enumerate() {
        *value = sample(at % SIZE[0], at / SIZE[0]);
    }
    for entropy_coding in [EntropyCoding::Cavlc, EntropyCoding::Cabac] {
        let mut session = Session::new(DesktopConfig {
            bitrate: 0,
            min_quantizer: 20,
            max_quantizer: 51,
            entropy_coding,
            ..config()
        });
        session.encode(&desktop, &FrameOptions::default());
        let usual = largest_difference(&session, &desktop);
        assert!(usual < 30 && session.encoder.is_complete(View::Main), "{usual}");

        // A part changes, with the lowest quality.
        let mut changed = desktop.planes.clone();
        for (at, value) in changed[0].iter_mut().enumerate() {
            let (x, y) = (at % SIZE[0], at / SIZE[0]);
            if (160..320).contains(&x) && (160..240).contains(&y) {
                *value = 90 + ((x * 7 + y * 13) % 23) as u8;
            }
        }
        let before = std::mem::replace(&mut desktop.planes, changed);
        session.encoder.set_quality(51, 51).expect("valid settings");
        session.encode(&desktop, &FrameOptions::default());
        session.encoder.set_quality(20, 51).expect("valid settings");
        let blurred = largest_difference(&session, &desktop);
        let mut count = 0;
        while session.encode(&desktop, &FrameOptions::default()) {
            count += 1;
            assert!(count < 60);
        }
        let last = largest_difference(&session, &desktop);
        assert!(session.encoder.is_complete(View::Main));
        assert!(blurred > usual + 10 && last <= usual + 2, "{usual} {blurred} {last}");
        desktop.planes = before;
    }
}

/// A packet that changes nothing also uses the connection, and after an error the decoder has nothing that counts.
#[test]
fn empty_packets_and_errors_are_counted() {
    let mut session = Session::new(config());
    let desktop = Desktop::new(Scene::Typing, SIZE);
    while !session.encoder.is_complete(View::Main) {
        session.encode(&desktop, &FrameOptions::default());
        assert!(session.sizes.len() < 100);
    }
    // The connection has time to carry all the packets.
    session.time += 10_000;
    let options = FrameOptions {
        always: true,
        ..FrameOptions::default()
    };
    assert!(session.encode(&desktop, &options) && session.encoder.is_complete(View::Main));
    let bits = session.sizes.last().map_or(0.0, |&bytes| bytes as f64 * 8.0);
    assert!(bits > 0.0 && session.encoder.rate.waiting() >= bits);
    assert!(session.encoder.missing(View::Main).is_empty());

    session.encoder.forget(0);
    assert!(!session.encoder.is_complete(View::Main));
    let missing = session.encoder.missing(View::Main);
    let whole = (SIZE[0] * SIZE[1]) as u32;
    assert_eq!(missing.iter().map(|area| area.width * area.height).sum::<u32>(), whole);
}
