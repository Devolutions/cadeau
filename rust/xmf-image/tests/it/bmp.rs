use xmf_image::{DecodeOptions, Image, ImageError, ImageFormat, ImageView};

/// A 2x2 image, as the native implementation writes it.
fn sample() -> Vec<u8> {
    let mut file = Vec::new();
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&70u32.to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&54u32.to_le_bytes());
    file.extend_from_slice(&40u32.to_le_bytes());
    file.extend_from_slice(&2i32.to_le_bytes());
    file.extend_from_slice(&(-2i32).to_le_bytes());
    file.extend_from_slice(&[1, 0, 32, 0]);
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&[0; 16]);
    file.extend(1..=16);
    file
}

fn patched(offset: usize, bytes: &[u8]) -> Vec<u8> {
    let mut file = sample();
    file[offset..offset + bytes.len()].copy_from_slice(bytes);
    file
}

fn decode(file: &[u8]) -> Result<Image, ImageError> {
    Image::decode(file, ImageFormat::Bmp)
}

#[test]
fn encoding_matches_the_expected_bytes() {
    let pixels: Vec<u8> = (1..=16).collect();
    let view = ImageView::new(&pixels, 2, 2, 8).expect("valid view");
    assert_eq!(view.encode(ImageFormat::Bmp).expect("encoded"), sample());
}

#[test]
fn padded_rows_keep_their_step() {
    let mut file = patched(34, &24u32.to_le_bytes());
    file.extend(17..=24);

    let image = decode(&file).expect("decoded");

    assert_eq!((image.width(), image.height(), image.step()), (2, 2, 12));
    assert_eq!(image.data(), (1..=24).collect::<Vec<u8>>());
}

#[test]
fn image_size_may_be_zero() {
    let image = decode(&patched(34, &[0; 4])).expect("decoded");
    assert_eq!(image.step(), 8);
    assert_eq!(image.data(), &sample()[54..]);
}

#[test]
fn pixels_offset_is_followed() {
    let mut file = patched(10, &60u32.to_le_bytes());
    file.splice(54..54, [0xAA; 6]);
    assert_eq!(decode(&file).expect("decoded").data(), &sample()[54..]);
}

#[test]
fn other_kinds_are_unsupported() {
    for (offset, bytes) in [
        (14, 12u32.to_le_bytes()), // OS/2 header.
        (22, 2i32.to_le_bytes()),  // From bottom to top.
        (28, [24, 0, 0, 0]),       // 24 bits per pixel.
        (30, 1u32.to_le_bytes()),  // Run-length encoding.
        (30, 3u32.to_le_bytes()),  // Color masks.
    ] {
        let error = decode(&patched(offset, &bytes)).expect_err("unsupported");
        assert!(
            matches!(error, ImageError::Unsupported { .. }),
            "{offset} {bytes:?}: {error:?}"
        );
    }
}

#[test]
fn invalid_headers_are_rejected() {
    for (offset, bytes) in [
        (0, *b"MB\0\0"),           // Signature.
        (10, 0u32.to_le_bytes()),  // Pixels inside the headers.
        (10, 55u32.to_le_bytes()), // Pixels past the end.
        (10, u32::MAX.to_le_bytes()),
        (14, u32::MAX.to_le_bytes()), // Header past the end.
        (18, (-2i32).to_le_bytes()),  // Negative width.
        (34, 15u32.to_le_bytes()),    // Image size smaller than the pixels.
        (34, 1u32.to_le_bytes()),
        (34, 18u32.to_le_bytes()), // Rows of 9 bytes, past the end.
        (34, 0x3FFF_FFFFu32.to_le_bytes()),
    ] {
        let error = decode(&patched(offset, &bytes)).expect_err("malformed");
        assert!(
            matches!(error, ImageError::Malformed { .. }),
            "{offset} {bytes:?}: {error:?}"
        );
    }

    for (offset, value) in [(18, 0), (18, i32::MAX), (22, 0)] {
        let error = decode(&patched(offset, &value.to_le_bytes())).expect_err("invalid dimensions");
        assert!(
            matches!(error, ImageError::InvalidDimensions { .. }),
            "{offset} {value}: {error:?}"
        );
    }
}

#[test]
fn huge_images_are_rejected_before_allocating() {
    let mut file = patched(18, &0x1000_0000i32.to_le_bytes());
    file[22..26].copy_from_slice(&i32::MIN.to_le_bytes());
    file[34..38].copy_from_slice(&[0; 4]);
    let error = decode(&file).expect_err("over the limit");
    assert!(matches!(error, ImageError::LimitExceeded), "{error:?}");

    // Without the limit, the length of the file is what prevents the allocation.
    let mut options = DecodeOptions::default();
    options.max_decoded_bytes = usize::MAX;
    let error = Image::decode_with(&file, ImageFormat::Bmp, &options).expect_err("truncated");
    assert!(
        matches!(error, ImageError::Malformed { .. } | ImageError::LimitExceeded),
        "{error:?}"
    );
}

#[test]
fn truncated_files_are_rejected() {
    let file = sample();
    for len in 0..file.len() {
        let error = decode(&file[..len]).expect_err("truncated");
        assert!(matches!(error, ImageError::Malformed { .. }), "{len}: {error:?}");
    }
}
