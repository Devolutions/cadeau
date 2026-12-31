//! Tests of the encoder: its files, read again.

#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)] // The numbers are small.

use {bytemuck as _, md5 as _, xmf_av1 as _, xmf_color as _}; // Used by the library, or by the other tests.

use xmf_avif::{encode, Decoder, EncodeError, Quality};

const PIXEL_LEN: usize = 4;

/// Gradients and a rectangle, without space between the rows.
fn picture(width: usize, height: usize, alpha: impl Fn(usize, usize) -> u8) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let is_inside = (width / 4..width / 2).contains(&x) && (height / 4..height / 2).contains(&y);
            let color = if is_inside {
                [20, 40, 220]
            } else {
                [x * 255 / width, 128, y * 255 / height].map(|value| value as u8)
            };
            pixels.extend(color);
            pixels.push(alpha(x, y));
        }
    }
    pixels
}

fn decode(file: &[u8], width: usize, height: usize) -> Vec<u8> {
    let decoder = Decoder::new(file).expect("a good file");
    assert_eq!((decoder.width() as usize, decoder.height() as usize), (width, height));
    assert!(!decoder.is_animated());
    let mut pixels = vec![0; width * height * PIXEL_LEN];
    decoder.decode(&mut pixels, width * PIXEL_LEN).expect("a good file");
    pixels
}

fn encode_all(pixels: &[u8], width: usize, height: usize, quality: u8) -> Vec<u8> {
    let quality = Quality::new(quality).expect("at most 100");
    encode(pixels, width * PIXEL_LEN, width as u32, height as u32, quality).expect("a good picture")
}

/// Mean of the squares of the differences of the visible colors, and largest difference of the transparency.
fn differences(a: &[u8], b: &[u8]) -> (f64, u8) {
    assert_eq!(a.len(), b.len());
    let (mut sum, mut count, mut max_alpha) = (0, 0, 0);
    for (a, b) in a.chunks_exact(PIXEL_LEN).zip(b.chunks_exact(PIXEL_LEN)) {
        max_alpha = max_alpha.max(a[3].abs_diff(b[3]));
        if a[3] > 0 {
            sum += (0..3).map(|i| u64::from(a[i].abs_diff(b[i])).pow(2)).sum::<u64>();
            count += 3;
        }
    }
    (sum as f64 / f64::from(count.max(1)), max_alpha)
}

#[test]
fn pictures_of_all_sizes_come_back() {
    let sizes = [
        (1, 1),
        (2, 1),
        (1, 2),
        (3, 5),
        (8, 8),
        (17, 31),
        (64, 64),
        (65, 129),
        (200, 150),
        (16384, 1),
        (1, 16384),
    ];
    for (width, height) in sizes {
        let opaque = picture(width, height, |_, _| 255);
        let file = encode_all(&opaque, width, height, 90);
        assert!(!Decoder::new(&file).expect("a good file").has_alpha());
        let decoded = decode(&file, width, height);
        assert_eq!(differences(&opaque, &decoded).1, 0);

        // The first pixel is always visible.
        let transparent = picture(
            width,
            height,
            |x, y| if x + y == 0 { 255 } else { (x * 255 / width) as u8 },
        );
        let has_alpha = transparent.chunks_exact(PIXEL_LEN).any(|pixel| pixel[3] < 255);
        let file = encode_all(&transparent, width, height, 90);
        assert_eq!(Decoder::new(&file).expect("a good file").has_alpha(), has_alpha);
        let (_, alpha) = differences(&transparent, &decode(&file, width, height));
        assert!(alpha <= 20, "{width}x{height}: {alpha}");
    }
}

#[test]
fn a_better_quality_has_smaller_differences() {
    let (width, height) = (320, 200);
    let pixels = picture(width, height, |x, y| ((x + y) / 2).min(255) as u8);
    let mut last = (0, f64::MAX);
    for quality in [0, 30, 60, 90, 100] {
        let file = encode_all(&pixels, width, height, quality);
        let (error, alpha) = differences(&pixels, &decode(&file, width, height));
        assert!(
            file.len() > last.0 && error < last.1,
            "quality {quality}: {} bytes, {error}",
            file.len()
        );
        assert!(alpha <= 24, "quality {quality}: {alpha}");
        last = (file.len(), error);
    }
    // What is left comes from the colors of the edges, which are shared by four pixels.
    assert!(last.1 < 12.0, "{}", last.1);
}

#[test]
fn colors_stay_the_same() {
    let colors = [
        [255, 255, 255],
        [0, 0, 0],
        [128, 128, 128],
        [0, 0, 255],
        [255, 0, 0],
        [0, 255, 0],
        [10, 200, 90],
    ];
    for color in colors {
        let pixels = [color[0], color[1], color[2], 255].repeat(40 * 30);
        let decoded = decode(&encode_all(&pixels, 40, 30, 100), 40, 30);
        for pixel in decoded.chunks_exact(PIXEL_LEN) {
            for (a, b) in pixel.iter().zip(color) {
                assert!(a.abs_diff(b) <= 2, "{pixel:?} for {color:?}");
            }
        }
    }
}

#[test]
fn hidden_colors_do_not_change_the_file() {
    let mut pixels = picture(100, 80, |x, _| if x < 50 { 0 } else { 255 });
    let file = encode_all(&pixels, 100, 80, 75);
    for (i, pixel) in pixels.chunks_exact_mut(PIXEL_LEN).enumerate() {
        if pixel[3] == 0 {
            pixel[..3].fill(i as u8);
        }
    }
    assert!(encode_all(&pixels, 100, 80, 75) == file);
}

#[test]
fn space_between_the_rows_is_ignored() {
    let (width, height, stride) = (30, 20, 30 * PIXEL_LEN + 7);
    let pixels = picture(width, height, |x, _| x as u8 * 8);
    let mut padded = Vec::new();
    for row in pixels.chunks_exact(width * PIXEL_LEN) {
        padded.extend_from_slice(row);
        padded.resize(padded.len() + 7, 99);
    }
    padded.truncate(padded.len() - 7);
    let quality = Quality::default();
    let file = encode(&padded, stride, 30, 20, quality).expect("all the rows are there");
    assert!(file == encode_all(&pixels, width, height, 90));

    let len = padded.len();
    for (pixels, stride) in [
        (&padded[..len - 1], stride),
        (&padded, 30 * PIXEL_LEN - 1),
        (&padded, usize::MAX),
        (&[], stride),
    ] {
        assert_eq!(
            encode(pixels, stride, 30, 20, quality),
            Err(EncodeError::BufferTooShort)
        );
    }
}

#[test]
fn wrong_sizes_are_errors() {
    let pixels = vec![0; 16385 * PIXEL_LEN];
    for (width, height) in [(0, 1), (1, 0), (16385, 1), (1, 16385), (u32::MAX, u32::MAX)] {
        let result = encode(&pixels, pixels.len(), width, height, Quality::default());
        assert_eq!(result, Err(EncodeError::InvalidSize), "{width}x{height}");
    }
    assert_eq!(Quality::new(101), None);
}

/// Names of the boxes, with those that are inside of others.
fn boxes(data: &[u8], names: &mut Vec<String>) {
    let mut rest = data;
    while !rest.is_empty() {
        let len = u32::from_be_bytes(rest[..4].try_into().expect("4 bytes")) as usize;
        let (current, next) = rest.split_at(len);
        let name = String::from_utf8(current[4..8].to_vec()).expect("letters");
        let start = match &*name {
            "iprp" | "ipco" => 8,
            "meta" | "iref" => 12,
            "iinf" => 14,
            _ => len,
        };
        names.push(name);
        boxes(&current[start..], names);
        rest = next;
    }
}

#[test]
fn files_have_the_boxes_of_the_format() {
    let list = |alpha| {
        let mut names = Vec::new();
        boxes(&encode_all(&picture(20, 10, |_, _| alpha), 20, 10, 90), &mut names);
        names.join(" ")
    };
    assert_eq!(
        list(255),
        "ftyp meta hdlr pitm iloc iinf infe iprp ipco ispe pixi av1C colr ipma mdat"
    );
    assert_eq!(
        list(100),
        "ftyp meta hdlr pitm iloc iinf infe infe iref auxl iprp ipco ispe pixi av1C colr pixi av1C auxC ipma mdat"
    );

    let brands = |width, height| {
        let file = encode_all(&vec![255; width * height * PIXEL_LEN], width, height, 0);
        String::from_utf8(file[8..file[3].into()].to_vec()).expect("letters")
    };
    assert_eq!(brands(20, 10), "avif\0\0\0\0avifmif1miafMA1B");
    // The baseline profile has a largest size.
    assert_eq!(brands(9000, 20), "avif\0\0\0\0avifmif1miaf");
}
