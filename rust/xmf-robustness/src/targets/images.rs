//! The readers of pictures.

use xmf_image::{DecodeOptions, Image, ImageFormat};

/// Largest size of the pixels.
const MAX_BYTES: usize = 4 << 20;

/// Pictures up to this size are also written, and read again.
const MAX_WRITTEN_BYTES: usize = 1 << 16;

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
        let row_len = image.width() as usize * 4;
        let rows = |image: &Image| -> Vec<u8> {
            let rows = image.data().chunks(image.step() as usize);
            rows.flat_map(|row| row[..row_len].iter().copied()).collect()
        };
        assert!(rows(&copy) == rows(&image), "{format:?} changes the pixels");
    }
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
