//! Whole files, and what they become when they are changed.

use md5::{Digest, Md5};
use xmf_jpeg::{DecodeError, Decoder};

use crate::media::{self, Random, FILES};

fn md5(data: &[u8]) -> String {
    format!("{:x}", Md5::digest(data))
}

fn file(name: &str) -> &'static [u8] {
    FILES.iter().find(|file| file.name == name).expect("a known file").data
}

/// Positions of the marker, and of what follows the segment.
fn segment(file: &[u8], marker: u8) -> (usize, usize) {
    let mut start = 2;
    loop {
        assert_eq!(file[start], 0xff);
        let len = usize::from(u16::from_be_bytes([file[start + 2], file[start + 3]]));
        if file[start + 1] == marker {
            return (start, start + 2 + len);
        }
        start += 2 + len;
    }
}

fn insert(file: &[u8], position: usize, bytes: &[u8]) -> Vec<u8> {
    [&file[..position], bytes, &file[position..]].concat()
}

#[test]
fn pictures_are_those_of_libjpeg_turbo() {
    let mut wrong = Vec::new();
    for file in &FILES {
        let (width, height, pixels) = media::decode(file.data).expect(file.name);
        assert_eq!((width, height), (83, 61), "{}", file.name);
        if md5(&pixels) != file.md5 {
            wrong.push((file.name, md5(&pixels)));
        }
    }
    assert_eq!(wrong, []);
}

#[test]
fn bytes_between_rows_are_kept() {
    for file in &FILES {
        let (width, _, expected) = media::decode(file.data).expect(file.name);
        let row_len = width as usize * 4;
        let stride = row_len + 3;
        let decoder = Decoder::new(file.data).expect(file.name);
        // Nothing is needed after the last row.
        let mut pixels = vec![0xa5; stride * 60 + row_len];
        decoder.decode(&mut pixels, stride).expect(file.name);
        for (row, expected) in pixels.chunks(stride).zip(expected.chunks(row_len)) {
            assert_eq!(&row[..row_len], expected);
            assert!(row[row_len..].iter().all(|&byte| byte == 0xa5));
        }

        let too_short = pixels.len() - 1;
        for (len, stride) in [(too_short, stride), (too_short, row_len - 1), (too_short, usize::MAX)] {
            assert_eq!(
                decoder.decode(&mut pixels[..len], stride),
                Err(DecodeError::BufferTooShort)
            );
        }
    }
}

#[test]
fn other_segments_are_ignored() {
    for file in &FILES {
        let expected = media::decode(file.data);
        let (quant, _) = segment(file.data, 0xdb);
        // A comment, a profile, useless bytes and several 0xff.
        let more = b"\xff\xfe\0\x05abc\xff\xe2\0\x02 ?\xff\0\xff\xff\xff";
        assert_eq!(
            media::decode(&insert(file.data, quant, more)),
            expected,
            "{}",
            file.name
        );
        assert_eq!(media::decode(&[file.data, b"after"].concat()), expected);
    }
}

#[test]
fn colors_depend_on_the_program() {
    let gray = |name| {
        let file = file(name);
        // Without the segments that tell what the colors are.
        let start = segment(file, 0xdb).0;
        [&file[..2], &file[start..]].concat()
    };
    let (_, _, colors) = media::decode(file("444")).expect("a valid file");
    let file = gray("444");
    assert_eq!(media::decode(&file).expect("a valid file").2, colors);
    let adobe = |transform| {
        insert(
            &file,
            2,
            &[b"\xff\xee\0\x0eAdobe\0\x64\0\0\0\0", &[transform][..]].concat(),
        )
    };
    assert_eq!(media::decode(&adobe(1)).expect("a valid file").2, colors);
    let rgb = media::decode(&adobe(0)).expect("a valid file").2;
    assert_ne!(rgb, colors);

    // Components with other names.
    let mut named = file.clone();
    let frame = segment(&named, 0xc0).0;
    let scan = segment(&named, 0xda).0;
    for (i, name) in b"RGB".iter().enumerate() {
        named[frame + 10 + i * 3] = *name;
        named[scan + 5 + i * 2] = *name;
    }
    assert_eq!(media::decode(&named).expect("a valid file").2, rgb);
}

#[test]
fn default_tables_can_be_missing() {
    // Made without optimized tables.
    let mut file = file("420").to_vec();
    let expected = media::decode(&file);
    while let Some(start) = file.windows(2).position(|marker| marker == [0xff, 0xc4]) {
        let len = usize::from(u16::from_be_bytes([file[start + 2], file[start + 3]]));
        file.drain(start..start + 2 + len);
    }
    assert_eq!(media::decode(&file), expected);
}

#[test]
fn cut_files_are_errors() {
    for file in &FILES {
        for len in 0..file.data.len() - 2 {
            let result = media::decode(&file.data[..len]);
            // The last byte can have nothing more than what fills it.
            let is_end = len + 3 >= file.data.len() - 2;
            assert!(result.is_err() || is_end, "{} {len}", file.name);
            if len > 1 && !is_end {
                assert_eq!(result, Err(DecodeError::Truncated), "{} {len}", file.name);
            }
        }
    }
    assert_eq!(media::decode(b"\x89PNG"), Err(DecodeError::NotJpeg));
}

#[test]
fn end_marker_is_only_needed_when_other_scans_can_follow() {
    for file in &FILES {
        let end = file.data.len() - 2;
        assert_eq!(file.data[end..], [0xff, 0xd9]);
        let is_progressive = matches!(file.name, "progressive" | "partial" | "averages");
        assert_eq!(
            media::decode(&file.data[..end]).is_err(),
            is_progressive,
            "{}",
            file.name
        );
    }
}

#[test]
fn unsupported_files_are_errors() {
    let baseline = file("420");
    let (frame, _) = segment(baseline, 0xc0);
    let change = |offset: usize, value| {
        let mut file = baseline.to_vec();
        file[frame + offset] = value;
        media::decode(&file)
    };
    for marker in [0xc3, 0xc5, 0xc9, 0xca] {
        assert!(matches!(change(1, marker), Err(DecodeError::Unsupported(_))));
    }
    assert!(matches!(change(4, 12), Err(DecodeError::Unsupported(_))), "precision");
    assert!(matches!(change(6, 0), Err(DecodeError::Unsupported(_))), "no height");
    assert!(matches!(change(8, 0), Err(DecodeError::Corrupt(_))), "no width");
    assert!(matches!(change(9, 2), Err(DecodeError::Unsupported(_))), "components");
    // Two samples of the second component for three of the first one.
    let mut data = baseline.to_vec();
    data[frame + 11] = 0x31;
    data[frame + 14] = 0x21;
    assert!(
        matches!(media::decode(&data), Err(DecodeError::Unsupported(_))),
        "sampling"
    );
    assert!(matches!(change(11, 0x02), Err(DecodeError::Corrupt(_))), "sampling");
    assert!(matches!(change(12, 3), Err(DecodeError::Corrupt(_))), "table");
}

#[test]
fn restart_markers_must_be_in_order() {
    let mut data = file("422").to_vec();
    let position = data
        .windows(2)
        .position(|marker| marker == [0xff, 0xd1])
        .expect("a restart marker");
    data[position + 1] = 0xd2;
    assert!(matches!(media::decode(&data), Err(DecodeError::Corrupt(_))));
}

#[test]
fn scans_cannot_be_repeated() {
    let data = file("progressive");
    let first = segment(data, 0xda).0;
    let len = data[first + 14..]
        .windows(2)
        .position(|marker| marker == [0xff, 0xc4])
        .expect("other tables");
    let second = first + 14 + len;
    let twice = insert(data, second, &data[first..second]);
    assert!(matches!(media::decode(&twice), Err(DecodeError::Corrupt(_))));
}

#[test]
fn scans_are_limited() {
    // A gray picture of one block, without colors.
    let quant = [&b"\xff\xdb\0\x43\0"[..], &[1; 64]].concat();
    let frame = b"\xff\xc2\0\x0b\x08\0\x08\0\x08\x01\x01\x11\0";
    // The code of the difference 0, in the default table.
    let mut data = [b"\xff\xd8", &quant[..], frame, b"\xff\xda\0\x08\x01\x01\0\0\0\0\x3f"].concat();
    let mut count = 1;
    let mut results = Vec::new();
    for position in 1..=63 {
        for shift in (0..10).rev() {
            let shifts = if shift == 9 { 9 } else { (shift + 1) << 4 | shift };
            data.extend(b"\xff\xda\0\x08\x01\x01\0");
            // The code of the end of the block.
            data.extend([position, position, shifts, 0b1010_1111]);
            count += 1;
            if count == 500 || count == 501 {
                results.push(media::decode(&[&data[..], b"\xff\xd9"].concat()));
            }
        }
    }
    assert_eq!(results[0], Ok((8, 8, [128, 128, 128, 255].repeat(64))));
    assert!(matches!(results[1], Err(DecodeError::Unsupported(_))));
}

#[test]
fn damaged_files_do_not_panic() {
    for file in &FILES {
        let mut random = Random::new(1);
        let mut errors = 0;
        for _ in 0..1500 {
            let damaged = media::damage(file.data, &mut random);
            // Damaged sizes can be large, and most of these files are damaged elsewhere.
            if Decoder::new(&damaged).is_ok_and(|decoder| decoder.width() * decoder.height() < 1 << 20) {
                errors += u32::from(media::decode(&damaged).is_err());
            } else {
                errors += 1;
            }
        }
        assert!(errors > 100, "{} {errors}", file.name);
    }
}

#[test]
fn huge_pictures_without_data_need_little_memory() {
    for name in ["420", "progressive"] {
        let mut data = file(name).to_vec();
        let frame = segment(&data, if name == "420" { 0xc0 } else { 0xc2 }).0;
        data[frame + 5..frame + 9].fill(0xff);
        let decoder = Decoder::new(&data).expect("valid headers");
        assert_eq!((decoder.width(), decoder.height()), (65535, 65535));
        struct Counting(Vec<u8>);
        impl xmf_jpeg::PixelBuffer for Counting {
            fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
                assert!(len < 100_000_000);
                self.0.resize(len, 0);
                &mut self.0
            }
        }
        let result = decoder.decode_into(&mut Counting(Vec::new()), 65535 * 4);
        assert!(result.is_err());
    }
}
