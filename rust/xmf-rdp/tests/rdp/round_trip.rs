//! The server, with the client.

use xmf_rdp::{
    AuxiliaryView, Client, Codec, ConfigError, Message, Quality, Rect, Server, ServerConfig, ServerError, Source,
};

use crate::screen::Screen;
use crate::server::{Picture, BYTES_PER_PIXEL};

const CODECS: [Codec; 3] = [Codec::Avc420, Codec::Avc444, Codec::Avc444V2];
/// Nothing is a multiple of 16.
const WIDTH: usize = 150;
const HEIGHT: usize = 75;
const WHOLE: Rect = Rect {
    x: 0,
    y: 0,
    width: WIDTH,
    height: HEIGHT,
};

fn source(picture: &Picture) -> Source<'_> {
    Source {
        data: &picture.bgra,
        stride: picture.width * BYTES_PER_PIXEL,
        width: picture.width,
        height: picture.height,
    }
}

fn server(codec: Codec, auxiliary_view: AuxiliaryView) -> Server {
    let mut config = ServerConfig::new(WIDTH, HEIGHT, codec);
    config.quality = Quality::Quantizer(4);
    config.auxiliary_view = auxiliary_view;
    Server::new(config).unwrap()
}

/// Copies a part of a picture.
fn copy(target: &mut Picture, from: &Picture, rect: Rect) {
    for y in rect.y..rect.y + rect.height {
        let row = (y * WIDTH + rect.x) * BYTES_PER_PIXEL..(y * WIDTH + rect.x + rect.width) * BYTES_PER_PIXEL;
        target.bgra[row.clone()].copy_from_slice(&from.bgra[row]);
    }
}

/// The parts of the surface in the main and in the auxiliary view.
fn regions(codec: Codec, data: &[u8]) -> [Vec<Rect>; 2] {
    let rects = |view: xmf_rdp::View<'_>| view.regions().map(|region| region.rect).collect();
    match Message::parse(codec, data).unwrap() {
        Message::Main(view) => [rects(view), Vec::new()],
        Message::Auxiliary(view) => [Vec::new(), rects(view)],
        Message::Both { main, auxiliary } => [rects(main), rects(auxiliary)],
    }
}

fn is_inside(rect: Rect, bounds: Rect) -> bool {
    rect.x >= bounds.x
        && rect.y >= bounds.y
        && rect.x + rect.width <= bounds.x + bounds.width
        && rect.y + rect.height <= bounds.y + bounds.height
}

/// The client always shows the surface, after changes of any size.
#[test]
fn the_client_shows_the_surface() {
    let parts = [
        Rect {
            x: 3,
            y: 5,
            width: 9,
            height: 13,
        },
        Rect {
            x: 100,
            y: 60,
            width: 50,
            height: 15,
        },
        Rect {
            x: 31,
            y: 0,
            width: 2,
            height: 75,
        },
        WHOLE,
        Rect {
            x: 0,
            y: 40,
            width: 150,
            height: 3,
        },
    ];
    for codec in [Codec::Avc444, Codec::Avc444V2] {
        for auxiliary_view in [AuxiliaryView::Together, AuxiliaryView::WhenStill] {
            let mut server = server(codec, auxiliary_view);
            let (mut client, mut screen) = (Client::default(), Screen::new(WIDTH, HEIGHT));
            let mut picture = Picture::text(WIDTH, HEIGHT, 0);
            for (i, part) in parts.into_iter().cycle().take(12).enumerate() {
                copy(&mut picture, &Picture::text(WIDTH, HEIGHT, i), part);
                let time = i64::try_from(i).unwrap() * 33;
                // The first message has the whole surface, whatever the caller says.
                let message = server.encode(source(&picture), &[part], time).unwrap().unwrap();
                assert_eq!(message.is_key_frame, i == 0);
                for rect in regions(codec, message.data).concat() {
                    assert!(is_inside(rect, message.bounds) && is_inside(rect, WHOLE));
                }
                client.decode(codec, message.data, screen.surface()).unwrap();
                if auxiliary_view == AuxiliaryView::Together {
                    assert!(!server.can_refine());
                }
                if let Some(message) = server.refine(time + 10).unwrap() {
                    client.decode(codec, message.data, screen.surface()).unwrap();
                }
                assert!(!server.can_refine());
                assert!(server.refine(time + 20).unwrap().is_none());
                assert!(
                    screen.has_full_chroma(&picture, WHOLE),
                    "{codec:?} {auxiliary_view:?} {i}"
                );
            }
        }
    }
}

#[test]
fn only_changes_are_sent() {
    let picture = Picture::text(WIDTH, HEIGHT, 0);
    for codec in CODECS {
        let mut server = server(codec, AuxiliaryView::Together);
        assert!(server.encode(source(&picture), &[], 0).unwrap().is_some());
        // The caller does not know what changed.
        assert!(server.encode(source(&picture), &[WHOLE], 33).unwrap().is_none());

        let mut changed = picture.clone();
        let pixel = (40 * WIDTH + 70) * BYTES_PER_PIXEL;
        changed.bgra[pixel..pixel + 3].copy_from_slice(&[0, 0, 255]);
        // Alpha has no meaning.
        changed.bgra[3] = 0;
        let message = server.encode(source(&changed), &[WHOLE], 66).unwrap().unwrap();
        let block = Rect {
            x: 64,
            y: 32,
            width: 16,
            height: 16,
        };
        assert_eq!(message.bounds, block);
        let [main, auxiliary] = regions(codec, message.data);
        assert_eq!(main, [block]);
        assert_eq!(auxiliary.len(), usize::from(codec != Codec::Avc420));

        // What is outside of the given parts is not looked at.
        assert!(server.encode(source(&picture), &[], 99).unwrap().is_none());
        let far = Rect {
            x: usize::MAX,
            y: 0,
            width: usize::MAX,
            height: 1,
        };
        assert!(server.encode(source(&picture), &[far], 132).unwrap().is_none());
        assert!(server.encode(source(&picture), &[block], 165).unwrap().is_some());
    }
}

/// Gray has no U and V, so the main view alone is enough.
#[test]
fn gray_text_has_no_auxiliary_view() {
    let gray = |seed| {
        let mut picture = Picture::text(WIDTH, HEIGHT, seed);
        for pixel in picture.bgra.chunks_mut(BYTES_PER_PIXEL) {
            pixel.copy_from_slice(&[pixel[0]; BYTES_PER_PIXEL]);
        }
        picture
    };
    for codec in [Codec::Avc444, Codec::Avc444V2] {
        let mut server = server(codec, AuxiliaryView::Together);
        for seed in 0..3 {
            let time = i64::try_from(seed).unwrap() * 33;
            let message = server.encode(source(&gray(seed)), &[WHOLE], time).unwrap().unwrap();
            assert!(regions(codec, message.data)[1].is_empty());
        }
        // It is needed again for the parts with colors.
        let message = server
            .encode(source(&Picture::text(WIDTH, HEIGHT, 0)), &[WHOLE], 99)
            .unwrap()
            .unwrap();
        assert!(!regions(codec, message.data)[1].is_empty());
    }
}

#[test]
fn a_late_auxiliary_view_is_only_for_large_changes() {
    let codec = Codec::Avc444V2;
    let mut server = server(codec, AuxiliaryView::WhenStill);
    let mut picture = Picture::text(WIDTH, HEIGHT, 0);
    // There is no picture yet.
    server.request_key_frame();
    assert!(!server.can_refine());
    assert!(server.refine(0).unwrap().is_none());

    let message = server.encode(source(&picture), &[], 0).unwrap().unwrap();
    let [main, auxiliary] = regions(codec, message.data);
    assert_eq!((main, auxiliary.len()), (vec![WHOLE], 0));

    // A small change does not wait for the view of the large one.
    let corner = Rect {
        x: 0,
        y: 0,
        width: 5,
        height: 5,
    };
    copy(&mut picture, &Picture::text(WIDTH, HEIGHT, 5), corner);
    let message = server.encode(source(&picture), &[corner], 33).unwrap().unwrap();
    assert!(regions(codec, message.data)[1].is_empty());
    assert!(server.can_refine());
    let message = server.refine(500).unwrap().unwrap();
    let [main, auxiliary] = regions(codec, message.data);
    assert_eq!((main.len(), auxiliary), (0, vec![WHOLE]));
    assert!(!message.is_key_frame);

    let part = Rect {
        x: 17,
        y: 17,
        width: 10,
        height: 10,
    };
    copy(&mut picture, &Picture::text(WIDTH, HEIGHT, 3), part);
    let message = server.encode(source(&picture), &[part], 533).unwrap().unwrap();
    assert!(regions(codec, message.data).iter().all(|rects| rects.len() == 1));
    assert!(!server.can_refine());
}

#[test]
fn a_new_client_can_start_at_a_key_frame() {
    let picture = Picture::text(WIDTH, HEIGHT, 0);
    for codec in CODECS {
        let mut server = server(codec, AuxiliaryView::Together);
        for time in [0, 33] {
            server.encode(source(&picture), &[WHOLE], time).unwrap();
        }
        server.request_key_frame();
        assert!(server.can_refine());
        let message = server.encode(source(&picture), &[], 66).unwrap().unwrap();
        assert!(message.is_key_frame);
        assert_eq!(message.bounds, WHOLE);
        let mut screen = Screen::new(WIDTH, HEIGHT);
        Client::default().decode(codec, message.data, screen.surface()).unwrap();
        assert_eq!(screen.has_full_chroma(&picture, WHOLE), codec != Codec::Avc420);
    }
}

/// The encoder leaves pictures out when there are too many bits. Nothing is lost.
#[test]
fn a_low_bitrate_loses_no_change() {
    for codec in CODECS {
        let mut config = ServerConfig::new(WIDTH, HEIGHT, codec);
        config.quality = Quality::Bitrate(60_000);
        let mut server = Server::new(config).unwrap();
        let (mut client, mut screen) = (Client::default(), Screen::new(WIDTH, HEIGHT));
        let mut picture = Picture::text(WIDTH, HEIGHT, 0);
        let mut left_out = 0;
        let mut time = 0;
        for seed in 0..40 {
            picture = Picture::text(WIDTH, HEIGHT, seed);
            match server.encode(source(&picture), &[WHOLE], time).unwrap() {
                Some(message) => {
                    client.decode(codec, message.data, screen.surface()).unwrap();
                }
                None => left_out += 1,
            }
            time += 33;
        }
        assert!(left_out > 0, "{codec:?}");
        // The surface is still now.
        for _ in 0..200 {
            time += 33;
            if let Some(message) = server.refine(time).unwrap() {
                client.decode(codec, message.data, screen.surface()).unwrap();
            }
        }
        assert!(!server.can_refine(), "{codec:?}");
        // The bottom of the picture shows whether it is the last one, even with a low quality.
        let other = Picture::text(WIDTH, HEIGHT, 35);
        assert!(screen.distance(&picture) < screen.distance(&other) / 2, "{codec:?}");
    }
}

#[test]
fn wrong_sizes_are_refused() {
    let new = |width, height, quality| {
        let mut config = ServerConfig::new(width, height, Codec::Avc444);
        config.quality = quality;
        Server::new(config).err()
    };
    let good = Quality::Quantizer(20);
    assert_eq!(new(1, 1, good), None);
    for (width, height) in [(0, 16), (16, 0), (70_000, 16), (usize::MAX, 16), (20_000, 20_000)] {
        assert_eq!(new(width, height, good), Some(ServerError::Config(ConfigError::Size)));
    }
    let error = ServerError::Config(ConfigError::Quantizer);
    assert_eq!(new(16, 16, Quality::Quantizer(52)), Some(error));
    assert!(new(16, 16, Quality::Bitrate(0)).is_some());

    let picture = Picture::text(WIDTH, HEIGHT, 0);
    let mut server = server(Codec::Avc420, AuxiliaryView::Together);
    let good = source(&picture);
    let bad = [
        Source {
            width: WIDTH - 1,
            ..good
        },
        Source {
            height: HEIGHT + 1,
            ..good
        },
        Source {
            stride: WIDTH * BYTES_PER_PIXEL - 1,
            ..good
        },
        Source {
            data: &good.data[1..],
            ..good
        },
        Source {
            stride: usize::MAX,
            ..good
        },
    ];
    for source in bad {
        assert_eq!(server.encode(source, &[], 0).err(), Some(ServerError::InvalidSource));
    }
    assert!(server.encode(good, &[], 0).unwrap().is_some());
}
