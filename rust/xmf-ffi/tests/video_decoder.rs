//! Decodes videos through the C interface, as applications do.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::c_int;
use core::mem::{self, size_of_val};
use core::sync::atomic::{AtomicU32, Ordering};
use core::{ptr, slice};
use std::env;
use std::ffi::CString;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::{fs, process};

use xmf_ffi::*;

const VP8: u32 = 1;
const VP9: u32 = 2;
const AV1: u32 = 3;
const H264: u32 = 10;

const ERROR_ARGUMENT: c_int = -1101;
const ERROR_DAMAGED: c_int = -1102;
const ERROR_UNSUPPORTED: c_int = -1103;
const ERROR_KEY_FRAME_NEEDED: c_int = -1104;
const ERROR_TOO_LARGE: c_int = -1105;
const ERROR_INTERNAL: c_int = -1107;

const MS: u64 = 1_000_000;

/// A copy of a picture.
#[derive(Debug, Clone, PartialEq)]
struct Picture {
    size: (u32, u32),
    bit_depth: u32,
    chroma: u32,
    colors: (u32, u32),
    time: u64,
    /// Without what is between the rows.
    planes: [Vec<u8>; 3],
    alpha: Option<Vec<u8>>,
    bgra: Vec<u8>,
}

fn new_frame() -> XmfVideoFrame {
    let mut frame: XmfVideoFrame = unsafe { mem::zeroed() };
    frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
    frame
}

struct Decoder(*mut XmfVideoDecoder);

impl Decoder {
    fn new(codec: u32, threads: u32) -> Self {
        let decoder = XmfVideoDecoder_New(codec, threads);
        assert!(!decoder.is_null());
        Self(decoder)
    }

    fn set_codec_private(&self, data: &[u8]) -> c_int {
        unsafe { XmfVideoDecoder_SetCodecPrivate(self.0, data.as_ptr(), data.len()) }
    }

    fn set_colors(&self, matrix: u32, range: u32) -> c_int {
        unsafe { XmfVideoDecoder_SetColors(self.0, matrix, range) }
    }

    fn decode(&self, packet: &[u8], time: u64) -> c_int {
        unsafe { XmfVideoDecoder_Decode(self.0, packet.as_ptr(), packet.len(), time) }
    }

    fn decode_with_alpha(&self, packet: &[u8], alpha: &[u8], time: u64) -> c_int {
        unsafe {
            XmfVideoDecoder_DecodeWithAlpha(self.0, packet.as_ptr(), packet.len(), alpha.as_ptr(), alpha.len(), time)
        }
    }

    fn flush(&self) {
        assert_eq!(unsafe { XmfVideoDecoder_Flush(self.0) }, 0);
    }

    fn reset(&self) {
        assert_eq!(unsafe { XmfVideoDecoder_Reset(self.0) }, 0);
    }

    fn next(&self) -> Option<XmfVideoFrame> {
        let mut frame = new_frame();
        match unsafe { XmfVideoDecoder_NextFrame(self.0, &mut frame) } {
            0 => None,
            1 => Some(frame),
            error => panic!("error {error}"),
        }
    }

    /// Converts the last picture, with room between the rows.
    fn to_bgra(&self, width: u32, height: u32) -> Result<Vec<u8>, c_int> {
        let stride = width as usize * 4 + 8;
        let mut bgra = vec![7; stride * height as usize - 8];
        let result =
            unsafe { XmfVideoDecoder_ToBgra(self.0, bgra.as_mut_ptr(), width, height, u32::try_from(stride).unwrap()) };
        if result < 0 {
            assert!(bgra.iter().all(|byte| *byte == 7));
            return Err(result);
        }
        let split = |row: &[u8]| {
            let (pixels, rest) = row.split_at(stride - 8);
            assert!(rest.iter().all(|byte| *byte == 7));
            pixels.to_vec()
        };
        Ok(bgra.chunks(stride).flat_map(split).collect())
    }

    /// Takes all the pictures that are ready.
    fn pictures(&self) -> Vec<Picture> {
        let mut pictures = Vec::new();
        while let Some(frame) = self.next() {
            pictures.push(copy(
                &frame,
                self.to_bgra(frame.width, frame.height).unwrap_or_default(),
            ));
        }
        pictures
    }

    fn decode_all(&self, packets: &[(u64, Vec<u8>)]) -> Vec<Picture> {
        let mut pictures = Vec::new();
        for (time, packet) in packets {
            assert_eq!(self.decode(packet, *time), 0);
            pictures.extend(self.pictures());
        }
        self.flush();
        pictures.extend(self.pictures());
        pictures
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { XmfVideoDecoder_Free(self.0) };
    }
}

fn copy(frame: &XmfVideoFrame, bgra: Vec<u8>) -> Picture {
    let (step_x, step_y) = match frame.chroma_format {
        0 | 4 => (1, 1),
        1 => (2, 2),
        2 => (2, 1),
        3 => (1, 2),
        format => panic!("{format}"),
    };
    assert_eq!(frame.reserved, 0);
    let copy_plane = |data: *const u8, stride: usize, (width, height): (u32, u32)| {
        let row = width as usize * if frame.bit_depth > 8 { 2 } else { 1 };
        let rows = (0..height as usize).map(|y| unsafe { slice::from_raw_parts(data.add(y * stride), row) });
        rows.collect::<Vec<_>>().concat()
    };
    let plane = |index: usize| {
        if index > 0 && frame.chroma_format == 0 {
            assert!(frame.planes[index].is_null());
            return Vec::new();
        }
        let steps = if index == 0 { (1, 1) } else { (step_x, step_y) };
        let size = (frame.width.div_ceil(steps.0), frame.height.div_ceil(steps.1));
        copy_plane(frame.planes[index], frame.strides[index], size)
    };
    let alpha =
        (!frame.alpha.is_null()).then(|| copy_plane(frame.alpha, frame.alpha_stride, (frame.width, frame.height)));
    Picture {
        size: (frame.width, frame.height),
        bit_depth: frame.bit_depth,
        chroma: frame.chroma_format,
        colors: (frame.color_matrix, frame.color_range),
        time: frame.time,
        planes: [plane(0), plane(1), plane(2)],
        alpha,
        bgra,
    }
}

/// Reads a file of a codec crate. Returns the packets, with 40 ms between them.
fn packets(path: &str) -> Vec<(u64, Vec<u8>)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(path);
    let data = fs::read(&path).unwrap();
    let packets: Vec<Vec<u8>> = if path.extension().unwrap() == "264" {
        xmf_h264::access_units(&data).map(<[u8]>::to_vec).collect()
    } else {
        let mut rest = &data[32..];
        let mut packets = Vec::new();
        while let Some((size, _)) = rest.split_first_chunk::<4>() {
            let size = u32::from_le_bytes(*size) as usize;
            packets.push(rest[12..12 + size].to_vec());
            rest = &rest[12 + size..];
        }
        packets
    };
    (0..).step_by(40).map(|time| time * MS).zip(packets).collect()
}

/// Copies the samples of the frame of a crate.
macro_rules! samples {
    ($frame:expr) => {
        $frame.planes().map(|plane| {
            let rows = plane.rows().map(<[u8]>::to_vec);
            rows.collect::<Vec<_>>().concat()
        })
    };
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn all_formats_are_decoded() {
    // The bits, the chroma format, the matrix and the range.
    let files = [
        ("xmf-vp8/tests/data/altref.ivf", VP8, (8, 1), (2, 0)),
        ("xmf-vp8/tests/data/cadeau.ivf", VP8, (8, 1), (2, 0)),
        ("xmf-vp9/tests/data/altref.ivf", VP9, (8, 1), (2, 1)),
        ("xmf-vp9/tests/data/i420-12bit.ivf", VP9, (12, 1), (2, 1)),
        ("xmf-vp9/tests/data/i422-10bit.ivf", VP9, (10, 2), (2, 1)),
        ("xmf-vp9/tests/data/i440.ivf", VP9, (8, 3), (2, 1)),
        ("xmf-vp9/tests/data/i444.ivf", VP9, (8, 4), (2, 1)),
        ("xmf-vp9/tests/data/scaled.ivf", VP9, (8, 1), (2, 1)),
        ("xmf-av1/tests/data/screen.ivf", AV1, (8, 1), (2, 1)),
        ("xmf-av1/tests/data/i420-10bit-grain.ivf", AV1, (10, 1), (2, 1)),
        ("xmf-av1/tests/data/i444-10bit.ivf", AV1, (10, 4), (2, 1)),
        ("xmf-av1/tests/data/monochrome.ivf", AV1, (8, 0), (2, 1)),
        ("xmf-av1/tests/data/scaled.ivf", AV1, (8, 1), (2, 1)),
        ("xmf-h264/tests/data/test_vd_1d.264", H264, (8, 1), (2, 1)),
        (
            "xmf-h264/tests/data/Cisco_Men_whisper_640x320_CABAC_Bframe_9.264",
            H264,
            (8, 1),
            (2, 1),
        ),
    ];
    for (path, codec, format, colors) in files {
        let packets = packets(path);
        let mut expected = Vec::new();
        macro_rules! decode {
            ($codec:ident) => {{
                let mut decoder = $codec::Decoder::new($codec::DecoderConfig::default());
                for (_, packet) in &packets {
                    decoder.decode(packet).unwrap();
                    while let Some(frame) = decoder.next_frame() {
                        expected.push(((frame.width(), frame.height()), samples!(frame)));
                    }
                }
                decoder
            }};
        }
        match codec {
            VP8 => drop(decode!(xmf_vp8)),
            VP9 => drop(decode!(xmf_vp9)),
            AV1 => drop(decode!(xmf_av1)),
            _ => {
                let mut decoder = decode!(xmf_h264);
                decoder.flush();
                while let Some(frame) = decoder.next_frame() {
                    expected.push(((frame.width(), frame.height()), samples!(frame)));
                }
            }
        }

        let decoder = Decoder::new(codec, 2);
        let pictures = decoder.decode_all(&packets);
        assert_eq!(pictures.len(), expected.len(), "{path}");
        assert!(!pictures.is_empty());
        for (picture, (size, planes)) in pictures.iter().zip(&expected) {
            assert_eq!((picture.bit_depth, picture.chroma), format, "{path}");
            assert_eq!(picture.colors, colors, "{path}");
            assert_eq!(picture.size, *size, "{path}");
            assert!(picture.planes == *planes, "{path}");
            assert_eq!(picture.bgra.len(), (size.0 * size.1 * 4) as usize, "{path}");
        }
        // Every time is there once and in order, even with B frames, except those of hidden pictures.
        assert!(pictures.windows(2).all(|pair| pair[0].time < pair[1].time), "{path}");
        if codec == H264 {
            assert!(pictures
                .iter()
                .map(|picture| picture.time)
                .eq(packets.iter().map(|packet| packet.0)));
        }
        assert!(decoder.next().is_none());
    }
}

/// There is a single result for 4:4:4, whichever function converts it.
#[test]
fn pictures_in_444_have_the_colors_of_the_other_conversions() {
    const BT709: u32 = 1;
    const FULL_RANGE: u32 = 2;

    let decoder = Decoder::new(VP9, 1);
    assert_eq!(decoder.set_colors(BT709, FULL_RANGE), 0);
    for picture in decoder.decode_all(&packets("xmf-vp9/tests/data/i444.ivf")) {
        let (width, height) = picture.size;
        let (row, step) = (width as usize, [width; 3]);
        let [y, u, v] = &picture.planes;
        let size = xmf_color::Size {
            width: row,
            height: height as usize,
        };
        let [y, u, v] = [y, u, v].map(|data| xmf_color::Plane { data, stride: row });
        let mut bgra = vec![0; picture.bgra.len()];
        let mut output = xmf_color::PlaneMut {
            data: &mut bgra,
            stride: row * 4,
        };
        xmf_color::yuv444_to_bgra(xmf_color::Yuv444 { y, u, v }, &mut output, size).unwrap();
        assert!(bgra == picture.bgra);

        let mut bgra = vec![0; picture.bgra.len()];
        let status = unsafe {
            Xpp_YCbCr444ToRGB_8u_P3AC4R(
                [y, u, v].map(|plane| plane.data.as_ptr()).as_ptr(),
                step.as_ptr(),
                bgra.as_mut_ptr(),
                width * 4,
                width,
                height,
            )
        };
        assert_eq!(status, 0);
        assert!(bgra == picture.bgra);
    }
}

/// Makes the private data of an MP4 file, and packets with sizes.
fn to_mp4(packets: &[(u64, Vec<u8>)]) -> (Vec<u8>, Vec<(u64, Vec<u8>)>) {
    let (mut sequence, mut parameters) = (Vec::new(), Vec::new());
    let mut converted = Vec::new();
    for (time, packet) in packets {
        let mut starts: Vec<usize> = (0..packet.len().saturating_sub(3))
            .filter(|start| packet[*start..].starts_with(&[0, 0, 1]))
            .map(|start| start + 3)
            .collect();
        starts.push(packet.len() + 3);
        let mut data = Vec::new();
        for pair in starts.windows(2) {
            let mut unit = &packet[pair[0]..pair[1] - 3];
            while let [rest @ .., 0] = unit {
                unit = rest;
            }
            match unit[0] & 31 {
                7 => sequence = unit.to_vec(),
                8 => parameters = unit.to_vec(),
                _ => {
                    data.extend(u32::try_from(unit.len()).unwrap().to_be_bytes());
                    data.extend(unit);
                }
            }
        }
        converted.push((*time, data));
    }
    let mut private = vec![1, sequence[1], sequence[2], sequence[3], 0xFF, 0xE1];
    for (set, count) in [(&sequence, None), (&parameters, Some(1))] {
        private.extend(count);
        private.extend(u16::try_from(set.len()).unwrap().to_be_bytes());
        private.extend(set);
    }
    (private, converted)
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn h264_packets_can_have_sizes() {
    let packets = packets("xmf-h264/tests/data/test_vd_1d.264");
    let expected = Decoder::new(H264, 1).decode_all(&packets);
    let (private, converted) = to_mp4(&packets);

    let decoder = Decoder::new(H264, 1);
    assert_eq!(decoder.set_codec_private(&private), 0);
    assert!(decoder.decode_all(&converted) == expected);
    // The private data stays.
    decoder.reset();
    assert!(decoder.decode_all(&converted) == expected);
    // Damaged data changes nothing.
    assert_eq!(decoder.set_codec_private(&private[..9]), ERROR_DAMAGED);
    decoder.reset();
    assert!(decoder.decode_all(&converted) == expected);
    // Without it, packets have start codes again.
    assert_eq!(decoder.set_codec_private(&[]), 0);
    assert!(decoder.decode_all(&packets) == expected);
}

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        // Tests that run at once can use the same name.
        static COUNT: AtomicU32 = AtomicU32::new(0);

        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        Self(env::temp_dir().join(format!("xmf-ffi-decoder-{}-{count}-{name}", process::id())))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// A gradient, and a square that moves.
fn screen(width: u32, height: u32, step: u32) -> Vec<u8> {
    let pixel = |x: u32, y: u32| {
        if (step * 8..step * 8 + 32).contains(&x) && (20..52).contains(&y) {
            [30, 60, 220, 255]
        } else {
            let byte = |value: u32| u8::try_from(value).unwrap();
            [byte(x * 200 / width), byte(y * 200 / height), 90, 255]
        }
    };
    (0..height)
        .flat_map(|y| (0..width).flat_map(move |x| pixel(x, y)))
        .collect()
}

/// Packets, with their time and whether they are key frames, and the colors of the file.
struct Recording {
    packets: Vec<(u64, Vec<u8>)>,
    keys: Vec<usize>,
    colors: (u32, u32),
}

/// Records 30 pictures, with a new size after 20.
fn record(codec: u32) -> Recording {
    let file = TempFile::new(&format!("{codec}.webm"));
    let path = CString::new(file.0.to_str().unwrap()).unwrap();
    unsafe {
        let recorder = XmfRecorder_New();
        assert!(XmfRecorder_SetCodec(
            recorder,
            if codec == H264 { 3 } else { codec - 1 }
        ));
        assert!(XmfRecorder_SetResizeMode(recorder, 1));
        XmfRecorder_SetFrameSize(recorder, 320, 200);
        XmfRecorder_SetFrameRate(recorder, 10);
        XmfRecorder_SetVideoQuality(recorder, 10);
        XmfRecorder_SetKeyFrameInterval(recorder, 1000);
        XmfRecorder_SetFileName(recorder, path.as_ptr());
        XmfRecorder_SetCurrentTime(recorder, 1);
        assert!(XmfRecorder_Init(recorder));
        for step in 0..30 {
            let (width, height) = if step < 20 { (320, 200) } else { (256, 244) };
            XmfRecorder_SetFrameSize(recorder, width, height);
            XmfRecorder_SetCurrentTime(recorder, 1 + u64::from(step) * 100);
            XmfRecorder_UpdateFrame(
                recorder,
                screen(width, height, step).as_ptr(),
                0,
                0,
                width,
                height,
                width * 4,
            );
        }
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);
    }

    let mut recording = Recording {
        packets: Vec::new(),
        keys: Vec::new(),
        colors: (0, 0),
    };
    let mut add = |time: u64, is_key: bool, data: &[u8]| {
        if is_key {
            recording.keys.push(recording.packets.len());
        }
        recording.packets.push((time, data.to_vec()));
    };
    if codec == H264 {
        let data = fs::read(&file.0).unwrap();
        let mut frames = xmf_mp4::Recording::parse(Cursor::new(data)).unwrap().into_frames();
        while let Some(frame) = frames.next_frame().unwrap() {
            add(frame.timestamp_ns, frame.is_keyframe, frame.data);
        }
        return recording;
    }
    unsafe {
        let reader = XmfWebMReader_Open(path.as_ptr(), ptr::null_mut());
        let mut info: XmfWebMTrackInfo = mem::zeroed();
        info.struct_size = u32::try_from(size_of_val(&info)).unwrap();
        assert_eq!(XmfWebMReader_GetTrack(reader, 1, &mut info), 0);
        assert_eq!(info.codec, codec);
        let mut frame: XmfWebMFrame = mem::zeroed();
        frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
        while XmfWebMReader_NextFrame(reader, &mut frame) == 1 {
            add(
                frame.time,
                frame.flags == 1,
                slice::from_raw_parts(frame.data, frame.size),
            );
        }
        XmfWebMReader_Close(reader);
        recording.colors = (info.color_matrix, info.color_range);
    }
    recording
}

/// Returns how far the average color of a part of the picture is from the one of the screen. The parts have a quarter of the width
/// and of the height.
///
/// The faults of an encoder mostly cancel out in an average, but wrong colors do not.
fn color_shift(picture: &[u8], screen: &[u8], (width, height): (u32, u32)) -> f64 {
    let mut parts = [([0.0; 3], 0.0); 16];
    let pixels = picture.chunks_exact(4).zip(screen.chunks_exact(4));
    for ((x, y), (a, b)) in (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).zip(pixels) {
        let (sums, count) = &mut parts[(y * 4 / height * 4 + x * 4 / width) as usize];
        for (sum, (a, b)) in sums.iter_mut().zip(a.iter().zip(b)) {
            *sum += f64::from(*a) - f64::from(*b);
        }
        *count += 1.0;
    }
    let shifts = parts
        .iter()
        .flat_map(|(sums, count)| sums.map(|sum: f64| (sum / count).abs()));
    shifts.fold(0.0, f64::max)
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn recordings_have_the_colors_of_the_screen() {
    for codec in [VP8, VP9, AV1, H264] {
        let Recording { packets, keys, colors } = record(codec);
        let decoder = Decoder::new(codec, 2);
        assert_eq!(decoder.set_colors(colors.0, colors.1), 0);
        let pictures = decoder.decode_all(&packets);
        assert_eq!(pictures.len(), packets.len());
        assert_eq!(pictures.len(), 30, "{codec}");
        let mut shifts = [f64::MAX; 2];
        for (step, (picture, (time, _))) in (0..).zip(pictures.iter().zip(&packets)) {
            assert_eq!((picture.time, picture.colors), (*time, (1, 2)), "{codec}");
            let (width, height) = picture.size;
            assert_eq!((width, height), if step < 20 { (320, 200) } else { (256, 244) });

            // The same bytes as with the function that applications use today.
            let mut expected = vec![0; picture.bgra.len()];
            let planes = picture.planes.each_ref().map(|plane| plane.as_ptr());
            let result = unsafe {
                Xpp_YCbCr420ToRGB_8u_P3AC4R(
                    planes.as_ptr(),
                    [width, width / 2, width / 2].as_ptr(),
                    expected.as_mut_ptr(),
                    width * 4,
                    width,
                    height,
                )
            };
            assert_eq!(result, 0);
            assert!(picture.bgra == expected, "{codec}");

            let screen = screen(width, height, step);
            let differences = picture.bgra.iter().zip(&screen).map(|(a, b)| u64::from(a.abs_diff(*b)));
            let mean = differences.sum::<u64>() as f64 / screen.len() as f64;
            assert!(mean < 8.0, "{codec}: {mean} at {time}");
            let shift = color_shift(&picture.bgra, &screen, picture.size);
            let best = &mut shifts[usize::from(step >= 20)];
            *best = best.min(shift);
        }
        // VP8 has less quality when the computer is busy, so only the best picture of each size counts. With the colors of BT.601
        // or of the studio range, it is 12 or more.
        assert!(shifts.iter().all(|shift| *shift < 6.0), "{codec}: {shifts:?}");

        // Pictures after a seek are the same.
        assert!(keys.len() > 2, "{codec}");
        for key in keys {
            decoder.decode(&packets[3].1, 0); // From another place, so this can fail.
            decoder.reset();
            assert!(decoder.next().is_none());
            assert!(decoder.decode_all(&packets[key..]) == pictures[key..], "{codec}");
        }
    }
}

#[test]
fn vpx_decoders_give_the_same_pictures() {
    for (path, codec) in [
        ("xmf-vp8/tests/data/partitions.ivf", VP8),
        ("xmf-vp9/tests/data/adaptive.ivf", VP9),
    ] {
        let packets = packets(path);
        let pictures = Decoder::new(codec, 1).decode_all(&packets);
        let mut pictures = pictures.iter();
        unsafe {
            let decoder = XmfVpxDecoder_Create(XmfVpxDecoderConfig {
                threads: 1,
                w: 0,
                h: 0,
                codec: c_int::try_from(codec).unwrap() - 1,
            });
            for (_, packet) in &packets {
                XmfVpxDecoder_Decode(decoder, packet.as_ptr(), u32::try_from(packet.len()).unwrap());
                let image = XmfVpxDecoder_GetNextFrame(decoder);
                if image.is_null() {
                    continue;
                }
                let picture = pictures.next().unwrap();
                assert_eq!(
                    picture.size,
                    (XmfVpxImage_GetWidth(image), XmfVpxImage_GetHeight(image))
                );
                let stride = usize::try_from(XmfVpxImage_GetStride(image, 0)).unwrap();
                let luma = XmfVpxImage_GetPlane(image, 0);
                for (y, row) in picture.planes[0].chunks_exact(picture.size.0 as usize).enumerate() {
                    assert!(row == slice::from_raw_parts(luma.add(y * stride), row.len()));
                }
                XmfVpxImage_Destroy(image);
            }
            XmfVpxDecoder_Destroy(decoder);
        }
        assert!(pictures.next().is_none());
    }
}

#[test]
fn colors_of_the_file_are_used_when_the_stream_has_none() {
    let first = |path: &str, codec: u32, matrix: u32, range: u32| {
        let decoder = Decoder::new(codec, 1);
        assert_eq!(decoder.set_colors(matrix, range), 0);
        assert_eq!(decoder.decode(&packets(path)[0].1, 0), 0);
        let frame = decoder.next().unwrap();
        (
            (frame.color_matrix, frame.color_range),
            decoder.to_bgra(frame.width, frame.height),
        )
    };
    let vp8 = |matrix, range| first("xmf-vp8/tests/data/altref.ivf", VP8, matrix, range);
    assert_eq!(vp8(6, 1).0, (6, 1));
    assert_eq!(vp8(0, 0).0, (2, 0));
    assert!(vp8(0, 0).1 == vp8(1, 2).1);
    assert!(vp8(0, 0).1 != vp8(6, 1).1);
    assert!(vp8(2, 1).1 == vp8(1, 1).1);
    // These cannot be converted, but the samples are there.
    assert_eq!(vp8(8, 1), ((8, 1), Err(ERROR_UNSUPPORTED)));
    assert_eq!(vp8(0, 2), ((0, 2), Err(ERROR_UNSUPPORTED)));

    // The range of VP9 streams without a matrix is only used when the file has none.
    let vp9 = |matrix, range| first("xmf-vp9/tests/data/altref.ivf", VP9, matrix, range).0;
    assert_eq!((vp9(6, 2), vp9(6, 0), vp9(0, 0)), ((6, 2), (6, 1), (2, 1)));
    let recording = record(VP9);
    let decoder = Decoder::new(VP9, 1);
    assert_eq!(decoder.set_colors(6, 1), 0);
    assert_eq!(decoder.decode_all(&recording.packets[..1])[0].colors, (1, 2));
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn wrong_calls_give_errors() {
    for codec in [0, 4, 9, 11, u32::MAX] {
        assert!(XmfVideoDecoder_New(codec, 1).is_null());
    }
    let none = ptr::null_mut();
    let mut frame = new_frame();
    unsafe {
        XmfVideoDecoder_Free(none);
        assert_eq!(XmfVideoDecoder_SetCodecPrivate(none, ptr::null(), 0), ERROR_ARGUMENT);
        assert_eq!(XmfVideoDecoder_SetColors(none, 1, 2), ERROR_ARGUMENT);
        assert_eq!(XmfVideoDecoder_Decode(none, [0].as_ptr(), 1, 0), ERROR_ARGUMENT);
        assert_eq!(XmfVideoDecoder_NextFrame(none, &mut frame), ERROR_ARGUMENT);
        assert_eq!(XmfVideoDecoder_Flush(none), ERROR_ARGUMENT);
        assert_eq!(XmfVideoDecoder_Reset(none), ERROR_ARGUMENT);
        assert_eq!(XmfVideoDecoder_ToBgra(none, [0].as_mut_ptr(), 1, 1, 4), ERROR_ARGUMENT);
    }
    for (codec, path) in [
        (VP8, "xmf-vp8/tests/data/altref.ivf"),
        (VP9, "xmf-vp9/tests/data/altref.ivf"),
        (AV1, "xmf-av1/tests/data/screen.ivf"),
        (H264, "xmf-h264/tests/data/test_vd_1d.264"),
    ] {
        let packets = packets(path);
        let decoder = Decoder::new(codec, 0);
        assert_eq!(decoder.set_colors(1, 3), ERROR_ARGUMENT);
        assert_eq!(decoder.decode(&packets[1].1, 0), ERROR_KEY_FRAME_NEEDED, "{path}");
        assert!(decoder.next().is_none());
        assert_eq!(decoder.to_bgra(1, 1), Err(ERROR_ARGUMENT));
        assert_eq!(decoder.decode(&packets[0].1, 5), 0, "{path}");
        assert_eq!(decoder.to_bgra(1, 1), Err(ERROR_ARGUMENT));
        if codec == H264 {
            decoder.flush();
        }
        unsafe {
            frame.struct_size -= 1;
            assert_eq!(XmfVideoDecoder_NextFrame(decoder.0, &mut frame), ERROR_ARGUMENT);
            assert_eq!(XmfVideoDecoder_NextFrame(decoder.0, ptr::null_mut()), ERROR_ARGUMENT);
            // A later version can have a larger structure.
            frame.struct_size += 9;
            assert_eq!(XmfVideoDecoder_NextFrame(decoder.0, &mut frame), 1);
            assert_eq!((frame.struct_size as usize, frame.time), (size_of_val(&frame) + 8, 5));
            frame.struct_size -= 8;
        }
        let (width, height) = (frame.width, frame.height);
        assert!(decoder.to_bgra(width, height).is_ok());
        for size in [(width + 1, height), (width, height - 1), (0, 0)] {
            assert_eq!(decoder.to_bgra(size.0.max(1), size.1.max(1)), Err(ERROR_ARGUMENT));
        }
        let mut bgra = vec![0; (width * height * 4) as usize];
        let convert = |data: *mut u8, stride| unsafe { XmfVideoDecoder_ToBgra(decoder.0, data, width, height, stride) };
        assert_eq!(convert(bgra.as_mut_ptr(), width * 4 - 1), ERROR_ARGUMENT);
        assert_eq!(convert(ptr::null_mut(), width * 4), ERROR_ARGUMENT);
        // The picture can still be converted after the last one was taken, but not once the decoder changed.
        assert!(decoder.next().is_none());
        assert_eq!(convert(bgra.as_mut_ptr(), width * 4), 0);
        // An empty packet does nothing.
        assert_eq!(decoder.decode(&[], 0), ERROR_ARGUMENT);
        assert_eq!(
            unsafe { XmfVideoDecoder_Decode(decoder.0, ptr::null(), 1, 0) },
            ERROR_ARGUMENT
        );
        assert_eq!(convert(bgra.as_mut_ptr(), width * 4), 0);
        decoder.reset();
        assert_eq!(convert(bgra.as_mut_ptr(), width * 4), ERROR_ARGUMENT);
    }
}

/// Changes packets in many ways. The decoders must give errors or wrong pictures, and nothing else.
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn damaged_packets_are_harmless() {
    let count: u32 = env::var("XMF_FUZZ_COUNT").map_or(40, |count| count.parse().unwrap());
    let mut state = env::var("XMF_FUZZ_SEED").map_or(1u64, |seed| seed.parse().unwrap());
    let mut random = move |end: usize| {
        state = state
            .wrapping_mul(0x5851_F42D_4C95_7F2D)
            .wrapping_add(0x1405_7B7E_F767_814F);
        usize::try_from(state >> 33).unwrap() % end
    };
    let files = [
        ("xmf-vp8/tests/data/partitions.ivf", VP8),
        ("xmf-vp9/tests/data/i422-10bit.ivf", VP9),
        ("xmf-vp9/tests/data/scaled.ivf", VP9),
        ("xmf-av1/tests/data/screen.ivf", AV1),
        ("xmf-av1/tests/data/i444-10bit.ivf", AV1),
        ("xmf-h264/tests/data/test_vd_1d.264", H264),
        ("xmf-h264/tests/data/Cisco_Men_whisper_640x320_CAVLC_Bframe_9.264", H264),
    ];
    for (path, codec) in files {
        let packets = packets(path);
        let (private, converted) = if codec == H264 {
            to_mp4(&packets)
        } else {
            Default::default()
        };
        let mut results = [0; 2];
        for round in 0..count {
            let decoder = Decoder::new(codec, round % 3);
            let has_sizes = codec == H264 && round % 2 == 1;
            if has_sizes {
                let mut private = private.clone();
                if round % 4 == 3 {
                    let at = random(private.len());
                    private[at] = random(256).to_le_bytes()[0];
                }
                assert_ne!(decoder.set_codec_private(&private), ERROR_INTERNAL);
            }
            for (time, packet) in if has_sizes { &converted } else { &packets }.iter().take(6) {
                let mut packet = packet.clone();
                match random(6) {
                    0 => packet.truncate(random(packet.len()) + 1),
                    1 => {
                        // The headers are at the start.
                        let at = random(packet.len().min(24));
                        packet[at] ^= 1 << random(8);
                    }
                    2 => {
                        for _ in 0..=random(8) {
                            let at = random(packet.len());
                            packet[at] = random(256).to_le_bytes()[0];
                        }
                    }
                    3 => {
                        let from = random(packet.len());
                        packet.drain(from..(from + random(9)).min(packet.len()));
                        packet.push(0);
                    }
                    _ => {}
                }
                let result = decoder.decode(&packet, *time);
                assert!(
                    (ERROR_INTERNAL + 1..=0).contains(&result),
                    "{path}: {result} in round {round}"
                );
                results[usize::from(result == 0)] += 1;
                while let Some(frame) = decoder.next() {
                    assert!(u64::from(frame.width) * u64::from(frame.height) <= 1 << 28);
                    if frame.width * 4 <= 1 << 14 && frame.height <= 1 << 12 {
                        assert_ne!(decoder.to_bgra(frame.width, frame.height), Err(ERROR_ARGUMENT));
                    }
                }
            }
            decoder.flush();
            while decoder.next().is_some() {}
        }
        assert!(results.iter().all(|count| *count > 0), "{path}: {results:?}");
    }
}

#[test]
fn huge_pictures_are_refused() {
    // A key frame of VP8 with 16383x16383 pixels is just accepted, so this is for VP9: the size of its picture is at the
    // same place in all key frames of profile 0.
    let mut packet = packets("xmf-vp9/tests/data/altref.ivf")[0].1.clone();
    packet[4] |= 0x0F;
    packet[5..9].fill(0xFF);
    let decoder = Decoder::new(VP9, 1);
    assert_eq!(decoder.decode(&packet, 0), ERROR_TOO_LARGE);
    assert!(decoder.next().is_none());
}

/// The transparency is a stream like the others. With the packets of the pictures, it is their Y plane.
#[test]
fn transparency_is_the_y_plane_of_other_packets() {
    let files = [
        (VP8, "xmf-vp8/tests/data/altref.ivf"),
        (VP9, "xmf-vp9/tests/data/altref.ivf"),
        (VP9, "xmf-vp9/tests/data/i420-12bit.ivf"),
        (VP9, "xmf-vp9/tests/data/i422-10bit.ivf"),
        (VP9, "xmf-vp9/tests/data/i444.ivf"),
    ];
    for (codec, path) in files {
        let packets = packets(path);
        for threads in [1, 4] {
            let decoder = Decoder::new(codec, threads);
            // The second time is after a seek.
            for _ in 0..2 {
                let mut pictures = Vec::new();
                for (time, packet) in &packets {
                    assert_eq!(decoder.decode_with_alpha(packet, packet, *time), 0, "{path}");
                    pictures.extend(decoder.pictures());
                }
                let opaque = Decoder::new(codec, threads).decode_all(&packets);
                assert_eq!(pictures.len(), opaque.len(), "{path}");
                for (picture, mut expected) in pictures.into_iter().zip(opaque) {
                    assert_eq!(expected.alpha, None);
                    assert!(expected.bgra.chunks(4).all(|pixel| pixel[3] == 255));
                    let y = expected.planes[0].clone();
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // At most 255.
                    let samples: Vec<u8> = if expected.bit_depth > 8 {
                        let max = f64::from((1u32 << expected.bit_depth) - 1);
                        let samples = y
                            .chunks(2)
                            .map(|sample| f64::from(u16::from_ne_bytes([sample[0], sample[1]])));
                        samples.map(|sample| (sample * 255.0 / max).round() as u8).collect()
                    } else {
                        y.clone()
                    };
                    for (pixel, alpha) in expected.bgra.chunks_mut(4).zip(samples) {
                        pixel[3] = alpha;
                    }
                    expected.alpha = Some(y);
                    assert!(picture == expected, "{path}, {} ms", expected.time / MS);
                }
                decoder.reset();
            }
        }
    }
}

#[test]
fn pictures_without_transparency_are_opaque() {
    let packets = packets("xmf-vp9/tests/data/cadeau.ivf");
    let expected = Decoder::new(VP9, 1).decode_all(&packets);
    let decoder = Decoder::new(VP9, 1);
    let mut pictures = Vec::new();
    for (index, (time, packet)) in packets.iter().enumerate() {
        let alpha: &[u8] = if index < 2 { packet } else { &[] };
        assert_eq!(decoder.decode_with_alpha(packet, alpha, *time), 0);
        pictures.extend(decoder.pictures());
    }
    assert!(pictures[..2].iter().all(|picture| picture.alpha.is_some()));
    assert!(pictures.len() > 2 && pictures[2..] == expected[2..]);

    // The transparency that comes later needs a key frame.
    let decoder = Decoder::new(VP9, 1);
    assert_eq!(decoder.decode(&packets[0].1, 0), 0);
    assert_eq!(
        decoder.decode_with_alpha(&packets[1].1, &packets[1].1, 1),
        ERROR_KEY_FRAME_NEEDED
    );
    assert!(decoder.pictures().is_empty());
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn wrong_transparency_gives_errors() {
    let packets = packets("xmf-vp9/tests/data/cadeau.ivf");
    let packet = packets[0].1.as_slice();
    let others = [
        ("xmf-vp9/tests/data/i444.ivf", ERROR_DAMAGED),
        ("xmf-vp9/tests/data/i420-12bit.ivf", ERROR_DAMAGED),
    ];
    let decoder = Decoder::new(VP9, 1);
    for (path, error) in others {
        let other = &self::packets(path)[0].1;
        assert_eq!(decoder.decode_with_alpha(packet, other, 0), error, "{path}");
        assert!(decoder.pictures().is_empty());
    }
    assert!(decoder.decode_with_alpha(packet, &packet[..packet.len() / 2], 0) < 0);
    assert!(decoder.pictures().is_empty());
    assert!(decoder.decode_with_alpha(&packet[..packet.len() / 2], packet, 0) < 0);
    assert!(decoder.pictures().is_empty());
    let null = unsafe { XmfVideoDecoder_DecodeWithAlpha(decoder.0, packet.as_ptr(), packet.len(), ptr::null(), 5, 0) };
    assert_eq!(null, ERROR_ARGUMENT);
    assert_eq!(decoder.decode_with_alpha(&[], packet, 0), ERROR_ARGUMENT);

    // It still works after all this.
    assert_eq!(decoder.decode_with_alpha(packet, packet, 0), 0);
    assert_eq!(decoder.pictures().len(), 1);

    for codec in [AV1, H264] {
        assert_eq!(
            Decoder::new(codec, 1).decode_with_alpha(packet, packet, 0),
            ERROR_UNSUPPORTED
        );
    }
}
