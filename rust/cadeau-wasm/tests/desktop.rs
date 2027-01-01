//! A screen that is sent to another computer, with the encoder and the joiner for pages.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]

use cadeau_wasm::desktop::{
    H264Colors, H264Encoder, H264EncoderConfig, H264Joiner, MainChroma, PacketInfo, PictureFormat, Rect,
};
use cadeau_wasm::pictures::Content;
use cadeau_wasm::pixels::PixelFormat;
use xmf_h264::{Decoder, Frame};

const WIDTH: usize = 200;
const HEIGHT: usize = 120;
const ALL: Rect = rect(0, 0, WIDTH, HEIGHT);
const COLORS: [H264Colors; 3] = [H264Colors::Yuv420, H264Colors::Yuv444, H264Colors::Yuv444V2];

const fn rect(x: usize, y: usize, width: usize, height: usize) -> Rect {
    Rect { x, y, width, height }
}

fn encoder(colors: H264Colors) -> H264Encoder {
    let mut config = H264EncoderConfig::new(WIDTH, HEIGHT);
    config.colors = colors;
    config.bitrate = None;
    (config.min_quantizer, config.max_quantizer) = (12, 12);
    H264Encoder::new(config).unwrap()
}

fn joiner(colors: H264Colors) -> H264Joiner {
    H264Joiner::new(WIDTH, HEIGHT, colors, MainChroma::Detect).unwrap()
}

/// Returns the samples as WebCodecs copies them.
fn samples(frame: &Frame, format: PictureFormat) -> Vec<u8> {
    let [y, u, v] = frame.planes();
    let mut samples: Vec<u8> = y.rows().flatten().copied().collect();
    match format {
        PictureFormat::I420 => samples.extend(u.rows().chain(v.rows()).flatten()),
        PictureFormat::Nv12 => {
            let chroma = u.rows().flatten().zip(v.rows().flatten());
            samples.extend(chroma.flat_map(|(u, v)| [*u, *v]));
        }
    }
    samples
}

fn average_error(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: u64 = a.iter().zip(b).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    #[allow(clippy::cast_precision_loss)]
    let error = sum as f64 / a.len() as f64;
    error
}

#[test]
fn the_other_side_has_the_same_image() {
    for colors in COLORS {
        let mut encoder = encoder(colors);
        let mut clients = [joiner(colors), joiner(colors), joiner(colors)];
        let mut other_decoder = Decoder::default();
        let mut expected = Content::Desktop.picture(WIDTH, HEIGHT, 0);
        for pixel in expected.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        encoder.put_pixels(&expected, PixelFormat::Bgra, ALL).unwrap();
        for step in 0..4 {
            match step {
                1 => {
                    let area = rect(30, 40, 50, 20);
                    encoder
                        .put_pixels(&[20, 200, 90, 255].repeat(50 * 20), PixelFormat::Rgba, area)
                        .unwrap();
                    for y in 40..60 {
                        let row = &mut expected[4 * (y * WIDTH + 30)..][..4 * 50];
                        row.copy_from_slice(&[90, 200, 20, 255].repeat(50));
                    }
                }
                // Both places have rows in common.
                2 => {
                    encoder.move_area([10, 20], rect(13, 36, 120, 60)).unwrap();
                    let before = expected.clone();
                    for y in 0..60 {
                        let from = &before[4 * ((20 + y) * WIDTH + 10)..][..4 * 120];
                        expected[4 * ((36 + y) * WIDTH + 13)..][..4 * 120].copy_from_slice(from);
                    }
                }
                _ => {}
            }
            encoder.encode(step * 200, false, false).unwrap();
            assert!(encoder.is_complete());
            let mut count = 0;
            while let Some(packet) = encoder.next_packet() {
                count += 1;
                let (data, is_second, areas) = (&packet.data, packet.is_second, &packet.areas);
                assert_eq!(packet.is_key_frame, step == 0 && !is_second, "{colors:?} {step}");
                let info = PacketInfo::new(data);
                assert!(info.has_picture && info.is_key_frame == packet.is_key_frame);
                assert!(clients[0].decode(data, is_second, areas).unwrap());
                other_decoder.decode(data).unwrap();
                let frame = other_decoder.next_frame().unwrap();
                let (width, height) = (frame.width() as usize, frame.height() as usize);
                for (client, format) in clients[1..].iter_mut().zip([PictureFormat::I420, PictureFormat::Nv12]) {
                    let samples = samples(&frame, format);
                    client.set_picture(is_second, format, width, height, &samples).unwrap();
                    client.draw(is_second, areas).unwrap();
                }
            }
            assert_eq!(count == 0, step == 3, "{colors:?} {step}");
            let images = clients
                .each_ref()
                .map(|client| client.pixels(PixelFormat::Bgra, ALL).unwrap());
            assert!(images[0] == images[1] && images[0] == images[2], "{colors:?} {step}");
            let error = average_error(&images[0], &expected);
            assert!(error < 3.0, "{colors:?} {step}: {error}");
        }
        let part = clients[0].pixels(PixelFormat::Rgba, rect(50, 60, 2, 1)).unwrap();
        assert_eq!(part.len(), 8);
        // Red, green, blue, alpha.
        assert!(part[3] == 255 && part[1] > part[2] && part[1] > part[0]);
    }
}

#[test]
fn colored_text_needs_the_second_picture() {
    let stripes = [[255, 0, 0, 255], [0, 0, 255, 255]].concat().repeat(WIDTH * HEIGHT / 2);
    let errors = COLORS.map(|colors| {
        let (mut encoder, mut client) = (encoder(colors), joiner(colors));
        encoder.put_pixels(&stripes, PixelFormat::Rgba, ALL).unwrap();
        encoder.encode(0, false, false).unwrap();
        while let Some(packet) = encoder.next_packet() {
            client.decode(&packet.data, packet.is_second, &packet.areas).unwrap();
        }
        average_error(&client.pixels(PixelFormat::Rgba, ALL).unwrap(), &stripes)
    });
    assert!(errors[0] > 30.0 && errors[1] < 5.0 && errors[2] < 5.0, "{errors:?}");
}

#[test]
fn a_new_client_can_start() {
    let mut encoder = encoder(H264Colors::Yuv420);
    encoder.encode(0, false, false).unwrap();
    while encoder.next_packet().is_some() {}
    // Without a change, there is nothing to send.
    encoder.encode(10, false, false).unwrap();
    assert!(encoder.next_packet().is_none());
    encoder.encode(20, true, false).unwrap();
    let packet = encoder.next_packet().unwrap();
    assert!(packet.is_key_frame);
    let mut client = joiner(H264Colors::Yuv420);
    assert!(client.decode(&packet.data, false, &[ALL]).unwrap());
    client.reset();
    assert!(client.draw(false, &[ALL]).is_err());
}

#[test]
fn wrong_calls_are_errors() {
    for (width, height) in [(0, 10), (10, 0), (40_000, 10), (10, 40_000)] {
        assert!(H264Encoder::new(H264EncoderConfig::new(width, height)).is_err());
        assert!(H264Joiner::new(width, height, H264Colors::Yuv420, MainChroma::Detect).is_err());
    }
    let mut encoder = encoder(H264Colors::Yuv420);
    let outside = [
        rect(0, 0, WIDTH + 1, 1),
        rect(0, HEIGHT, 1, 1),
        rect(usize::MAX, 0, 2, 1),
        rect(0, 1, 1, usize::MAX),
    ];
    let mut client = joiner(H264Colors::Yuv420);
    for area in outside {
        assert!(
            encoder.put_pixels(&[0; 4], PixelFormat::Rgba, area).is_err(),
            "{area:?}"
        );
        assert!(encoder.move_area([0, 0], area).is_err(), "{area:?}");
        assert!(client.pixels(PixelFormat::Rgba, area).is_err(), "{area:?}");
    }
    assert!(encoder.move_area([WIDTH, 0], rect(0, 0, 1, 1)).is_err());
    assert!(encoder
        .put_pixels(&[0; 5], PixelFormat::Rgba, rect(0, 0, 1, 1))
        .is_err());
    assert!(encoder.put_pixels(&[], PixelFormat::Rgba, rect(5, 5, 0, 7)).is_ok());
    assert!(encoder.set_quality(40, 20).is_err() && encoder.set_rate(Some(1), 30.0).is_err());
    for (width, height, len) in [(16, 16, 383), (16, 16, 385), (0, 0, 0), (usize::MAX, usize::MAX, 2)] {
        let samples = vec![0; len];
        let result = client.set_picture(false, PictureFormat::I420, width, height, &samples);
        assert!(result.is_err(), "{width}x{height}, {len}");
    }
    assert!(client.draw(false, &[ALL]).is_err());
    assert!(!client.decode(&[], false, &[ALL]).unwrap_or(false));
    assert!(!client.decode(&[0, 0, 1, 0x65, 1, 2, 3], false, &[ALL]).unwrap_or(false));
}

#[test]
fn many_changes_are_one() {
    let (mut encoder, mut client) = (encoder(H264Colors::Yuv420), joiner(H264Colors::Yuv420));
    for index in 0..3000 {
        let area = rect(index % WIDTH, index / WIDTH, 1, 1);
        encoder.put_pixels(&[255; 4], PixelFormat::Rgba, area).unwrap();
        encoder.move_area([0, 0], rect(index % WIDTH, 50, 1, 1)).unwrap();
    }
    encoder.encode(0, false, false).unwrap();
    while let Some(packet) = encoder.next_packet() {
        client.decode(&packet.data, packet.is_second, &packet.areas).unwrap();
    }
    let error = |y| {
        average_error(
            &client.pixels(PixelFormat::Rgba, rect(0, y, WIDTH, 1)).unwrap(),
            &[255; 4 * WIDTH],
        )
    };
    assert!(error(3) < 6.0 && error(50) < 6.0 && error(80) > 100.0);
}
