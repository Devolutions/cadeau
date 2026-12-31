//! Sharp edges between flat colours must stay sharp: windows and buttons have many of them.

#![allow(unused_crate_dependencies, clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::time::Duration;

use xmf_av1::{encode_picture, Decoder, Encoder, EncoderConfig, Image, ImagePlane, PictureConfig};

const WIDTH: usize = 136;
const HEIGHT: usize = 144;

/// The planes of a picture, one after the other.
type Planes = [Vec<u8>; 3];

/// Draws a picture. The chroma planes have two values that depend on luma.
fn draw(luma: impl Fn(usize, usize) -> u8) -> Planes {
    let plane = |shift: usize, value: &dyn Fn(u8) -> u8| {
        let places = (0..HEIGHT >> shift).flat_map(|y| (0..WIDTH >> shift).map(move |x| (x << shift, y << shift)));
        places.map(|(x, y)| value(luma(x, y))).collect()
    };
    [
        plane(0, &|luma| luma),
        plane(1, &|luma| 64 + luma / 2),
        plane(1, &|luma| 192 - luma / 2),
    ]
}

fn image(planes: &Planes) -> Image<'_> {
    let strides = [WIDTH, WIDTH / 2, WIDTH / 2];
    let mut parts = planes
        .iter()
        .zip(strides)
        .map(|(data, stride)| ImagePlane { data, stride });
    let planes = std::array::from_fn(|_| parts.next().unwrap());
    Image::new(WIDTH as u32, HEIGHT as u32, planes).unwrap()
}

/// Decodes a packet, and returns the largest differences of luma and of chroma.
fn differences(decoder: &mut Decoder, packet: &[u8], planes: &Planes) -> [u8; 2] {
    decoder.decode(packet).unwrap();
    let frame = decoder.next_frame().unwrap();
    let mut largest = [0; 2];
    for (index, (decoded, source)) in frame.planes().iter().zip(planes).enumerate() {
        let samples = decoded.rows().flatten().zip(source);
        let difference = samples.map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        largest[index.min(1)] = difference.max(largest[index.min(1)]);
    }
    largest
}

/// The largest differences of luma and of chroma that are allowed for a quality.
fn limits(quality: u8) -> [u8; 2] {
    match quality {
        0 => [16, 60],
        1..=75 => [2, 16],
        _ => [2, 6],
    }
}

fn is_sharp(differences: [u8; 2], limits: [u8; 2]) -> bool {
    differences[0] <= limits[0] && differences[1] <= limits[1]
}

fn picture_differences(planes: &Planes, quality: u8) -> [u8; 2] {
    let packet = encode_picture(&image(planes), &PictureConfig::new(quality)).unwrap();
    differences(&mut Decoder::default(), &packet, planes)
}

/// Pictures with an edge at each multiple of 4, in both directions.
fn edges() -> impl Iterator<Item = (String, Planes)> {
    let columns = (4..WIDTH).step_by(4).map(|edge| {
        let planes = draw(|x, _| if x < edge { 40 } else { 230 });
        (format!("edge at column {edge}"), planes)
    });
    let rows = (4..HEIGHT).step_by(4).map(|edge| {
        let planes = draw(|_, y| if y < edge { 40 } else { 230 });
        (format!("edge at row {edge}"), planes)
    });
    columns.chain(rows)
}

#[test]
fn edges_of_pictures_are_sharp() {
    for (name, planes) in edges() {
        for quality in [0, 25, 50, 75, 90, 100] {
            let found = picture_differences(&planes, quality);
            assert!(is_sharp(found, limits(quality)), "{name}, quality {quality}: {found:?}");
        }
    }
}

#[test]
fn edges_of_recordings_are_sharp() {
    let flat = draw(|_, _| 40);
    for (name, planes) in edges() {
        for max_quantizer in [30, 100, 255] {
            let mut config = EncoderConfig::new(WIDTH as u32, HEIGHT as u32);
            config.max_quantizer = max_quantizer;
            let mut encoder = Encoder::new(config).unwrap();
            let mut decoder = Decoder::default();
            // The edge is there from the start, goes away, and comes back.
            for (index, planes) in [&planes, &flat, &planes].into_iter().enumerate() {
                let time = Duration::from_millis(100) * index as u32;
                let packet = encoder.encode(&image(planes), time, false).unwrap();
                let found = differences(&mut decoder, &packet.data, planes);
                assert!(
                    is_sharp(found, [2, 6]),
                    "{name}, quantizer {max_quantizer}, frame {index}: {found:?}"
                );
            }
        }
    }
}

/// Small squares on a flat picture, alone in a block of 64x64 or at its border.
fn spots() -> impl Iterator<Item = (String, Planes)> {
    let sides = [8, 16, 24].into_iter();
    let squares = sides.flat_map(|side| (0..=128 - side).step_by(8).map(move |start| (side, start)));
    squares.flat_map(|(side, start)| {
        [(start, 0), (0, start), (start, start)].map(|(left, top)| {
            let is_in = move |x: usize, y: usize| (left..left + side).contains(&x) && (top..top + side).contains(&y);
            let planes = draw(|x, y| if is_in(x, y) { 0 } else { 255 });
            (format!("square of {side} at {left}, {top}"), planes)
        })
    })
}

/// Only checks luma: the error of such a small square in the chroma planes depends on the quality.
#[test]
fn small_squares_are_sharp() {
    let flat = draw(|_, _| 255);
    for (name, planes) in spots() {
        for quality in [50, 90, 100] {
            let [luma, _] = picture_differences(&planes, quality);
            assert!(luma <= 2, "{name}, quality {quality}: {luma}");
        }
        let mut encoder = Encoder::new(EncoderConfig::new(WIDTH as u32, HEIGHT as u32)).unwrap();
        let mut decoder = Decoder::default();
        for (index, planes) in [&planes, &flat, &planes].into_iter().enumerate() {
            let time = Duration::from_millis(100) * index as u32;
            let packet = encoder.encode(&image(planes), time, false).unwrap();
            let [luma, _] = differences(&mut decoder, &packet.data, planes);
            assert!(luma <= 2, "{name}, frame {index}: {luma}");
        }
    }
}

/// Flat squares with many colours cannot have a palette.
#[test]
fn flat_squares_are_sharp() {
    for side in [8, 16, 32] {
        let planes = draw(|x, y| ((x / side * 89 + y / side * 151) % 256) as u8);
        for quality in [50, 75, 90, 100] {
            let found = picture_differences(&planes, quality);
            assert!(
                is_sharp(found, limits(quality)),
                "squares of {side}, quality {quality}: {found:?}"
            );
        }
    }
}
