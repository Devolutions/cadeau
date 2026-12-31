//! The readers of pictures.

use xmf_image::{AvifQuality, DecodeOptions, EncodeOptions, Image, ImageFormat, ImageView, JpegQuality};

/// Largest size of the pixels.
const MAX_BYTES: usize = 4 << 20;

/// Pictures up to this size are also written, and read again.
const MAX_WRITTEN_BYTES: usize = 1 << 16;

/// Returns the rows without what is between them.
fn pixels_of(image: &Image) -> Vec<u8> {
    let row_len = image.width() as usize * 4;
    let rows = image.data().chunks(image.step() as usize);
    rows.flat_map(|row| row[..row_len].iter().copied()).collect()
}

fn check(file: &[u8], format: ImageFormat) {
    let mut options = DecodeOptions::default();
    options.max_decoded_bytes = MAX_BYTES;
    let Ok(image) = Image::decode_with(file, format, &options) else {
        return;
    };
    assert!(image.data().len() <= MAX_BYTES);
    assert_eq!(image.data().len(), image.step() as usize * image.height() as usize);
    if image.data().len() > MAX_WRITTEN_BYTES {
        return;
    }
    for format in [ImageFormat::Png, ImageFormat::Bmp, ImageFormat::WebP] {
        let file = image.as_view().encode(format).expect("the picture is valid");
        let copy = Image::decode(&file, format).expect("the file is valid");
        assert_eq!((copy.width(), copy.height()), (image.width(), image.height()));
        assert!(pixels_of(&copy) == pixels_of(&image), "{format:?} changes the pixels");
    }
    check_jpeg_encoder(&image, file.len());
    check_avif_encoder(&image, file.len());
}

/// Largest difference of a gray pixel after the best quality.
///
/// The 64 coefficients of a block are rounded by at most a half. The sum of the squares is the same for the pixels, so it is
/// at most 16, and a pixel changes by at most 4. The rest is for the rounding of the transforms.
const MAX_JPEG_DIFFERENCE: u8 = 6;

fn check_jpeg_encoder(image: &Image, seed: usize) {
    let (width, height) = (image.width(), image.height());
    let encode = |pixels: &[u8], step: u32, quality: u8| {
        let mut options = EncodeOptions::default();
        options.jpeg_quality = JpegQuality::new(quality).expect("the quality is valid");
        let view = ImageView::new(pixels, width, height, step).expect("the picture is valid");
        let file = view
            .encode_with(ImageFormat::Jpeg, &options)
            .expect("the picture is valid");
        let copy = Image::decode(&file, ImageFormat::Jpeg).expect("the file is valid");
        assert_eq!((copy.width(), copy.height()), (width, height));
        pixels_of(&copy)
    };
    encode(
        image.data(),
        image.step(),
        u8::try_from(seed % 101).expect("at most 100"),
    );

    // The colors have a lower resolution, but not the gray.
    let pixels = pixels_of(image);
    let gray: Vec<u8> = pixels
        .chunks_exact(4)
        .flat_map(|pixel| [pixel[1], pixel[1], pixel[1], 255])
        .collect();
    let copy = encode(&gray, width * 4, 100);
    assert_eq!(copy.len(), gray.len());
    let mut pairs = gray.iter().zip(&copy);
    assert!(
        pairs.all(|(a, b)| a.abs_diff(*b) <= MAX_JPEG_DIFFERENCE),
        "JPEG changes the pixels"
    );
}

/// Largest average of the differences after the best quality of AVIF. It is less than 1 for noise, but the edges of a small picture
/// can have more.
const MAX_AVERAGE_AVIF_DIFFERENCE: u64 = 10;

fn check_avif_encoder(image: &Image, seed: usize) {
    let (width, height) = (image.width(), image.height());
    let encode = |pixels: &[u8], step: u32, quality: u8| {
        let mut options = EncodeOptions::default();
        options.avif_quality = AvifQuality::new(quality).expect("the quality is valid");
        let view = ImageView::new(pixels, width, height, step).expect("the picture is valid");
        let file = view
            .encode_with(ImageFormat::Avif, &options)
            .expect("the picture is valid");
        let copy = Image::decode(&file, ImageFormat::Avif).expect("the file is valid");
        assert_eq!((copy.width(), copy.height()), (width, height));
        pixels_of(&copy)
    };
    encode(
        image.data(),
        image.step(),
        u8::try_from(seed % 101).expect("at most 100"),
    );

    let gray: Vec<u8> = pixels_of(image)
        .chunks_exact(4)
        .flat_map(|pixel| [pixel[1], pixel[1], pixel[1], 255])
        .collect();
    let copy = encode(&gray, width * 4, 100);
    let sum: u64 = gray.iter().zip(&copy).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    assert!(
        sum <= MAX_AVERAGE_AVIF_DIFFERENCE * gray.len() as u64,
        "AVIF changes the pixels"
    );
    assert!(
        copy.chunks_exact(4).all(|pixel| pixel[3] == 255),
        "AVIF changes the transparency"
    );
}

fn crc_32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// Repairs the checksums of the chunks. Otherwise, any damage is found at once.
fn repair_checksums(file: &[u8]) -> Vec<u8> {
    const SIGNATURE_LEN: usize = 8;

    let mut file = file.to_vec();
    let mut start = SIGNATURE_LEN;
    while let Some(Ok(len)) = file.get(start..start.saturating_add(4)).map(<[u8; 4]>::try_from) {
        let kind = start + 4;
        let end = usize::try_from(u32::from_be_bytes(len))
            .ok()
            .and_then(|len| len.checked_add(kind + 4));
        let Some(end) = end.filter(|end| *end <= file.len().saturating_sub(4)) else {
            break;
        };
        let crc = crc_32(&file[kind..end]);
        file[end..end + 4].copy_from_slice(&crc.to_be_bytes());
        start = end + 4;
    }
    file
}

pub(crate) fn png(data: &[u8]) {
    check(&repair_checksums(data), ImageFormat::Png);
}

pub(crate) fn bmp(data: &[u8]) {
    check(data, ImageFormat::Bmp);
}

pub(crate) fn webp(data: &[u8]) {
    check(data, ImageFormat::WebP);
}

pub(crate) fn avif(data: &[u8]) {
    check(data, ImageFormat::Avif);
}

pub(crate) fn jpeg(data: &[u8]) {
    check(data, ImageFormat::Jpeg);
}
