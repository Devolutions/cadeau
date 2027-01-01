//! Tests of the encoder for copies, with the settings that it needs in real use.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

#[allow(dead_code)] // The other tests use the rest.
mod recordings;

use std::io::Cursor;
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use recordings::{codecs, TempFile};
use xmf_bitstream as _;
use xmf_color::{ChromaFormat, Plane, Range as ColorRange, Size};
use xmf_media::{
    rewrite_file, webm_track, Chroma, Colors, CopyEncoder, EncodeError, EncoderInput, EncoderSettings, FileHeader,
    Group, PictureBuffer, PictureEncoder, PictureFormat, Rewrite, RewriteError, Summary, VideoCodec, VideoDecoder,
    VideoEncoder, VideoFile,
};
use xmf_webm::{Dimensions, Frame, Muxer, SegmentHeader};
use {xmf_opus as _, xmf_vorbis as _};

const MS: u64 = 1_000_000;
/// Time between two pictures.
const STEP_MS: u32 = 100;
const PICTURES: u32 = 30;
/// There is a key frame every so many pictures.
const KEY_FRAMES: u32 = 10;
const SIZE: Size = Size { width: 160, height: 96 };

/// Codes of H.273 for BT.601.
const BT601: u32 = 6;

/// Text-like picture in BGRA, which moves with the index.
fn screen(size: Size, index: u32) -> Vec<u8> {
    let index = index as usize;
    let pixel = |x: usize, y: usize| {
        let x = x + index * 3;
        let is_ink = y % 12 < 8 && (x * 7 + y / 12 * 5) % 11 < 4 && (x + y) % 3 != 0;
        if is_ink {
            [40, 30, 20, 255]
        } else {
            [230, 240, 200, 255]
        }
    };
    (0..size.height)
        .flat_map(|y| (0..size.width).flat_map(move |x| pixel(x, y)))
        .collect()
}

/// Settings of a recording.
#[derive(Clone, Copy)]
struct Source {
    codec: VideoCodec,
    size: Size,
    chroma: Chroma,
    colors: Colors,
}

impl Source {
    fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            size: SIZE,
            chroma: Chroma::I420,
            colors: Colors::SCREEN,
        }
    }

    /// Makes the file: MP4 for H.264, and WebM for the other codecs.
    fn save(self, name: &str) -> TempFile {
        let [width, height] = [self.size.width, self.size.height].map(|side| u32::try_from(side).unwrap());
        let settings = EncoderSettings {
            bitrate: 1000,
            has_timed_key_frames: true,
            chroma: self.chroma,
            colors: self.colors,
            max_quantizer: Some(20),
            is_live: false,
            ..EncoderSettings::screen(width, height, 10, 10)
        };
        let mut encoder = VideoEncoder::new(self.codec, settings).unwrap();
        let mut input = EncoderInput::with_chroma(self.size, self.chroma).unwrap();
        let mut packets = Vec::new();
        for index in 0..PICTURES {
            let data = screen(self.size, index);
            let stride = self.size.width * 4;
            assert!(input.update_all(Plane { data: &data, stride }, self.size));
            let time = i64::from(index * STEP_MS);
            let packet = encoder.encode(&input, time, STEP_MS.into(), index % KEY_FRAMES == 0);
            let packet = packet.unwrap().unwrap();
            packets.push((
                u64::from(index * STEP_MS) * MS,
                packet.is_key_frame,
                packet.data.to_vec(),
            ));
        }

        let name = format!("copy-{name}-{}", self.codec);
        if self.codec == VideoCodec::H264 {
            let mut video = xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264);
            video.colour = self.colors.to_mp4();
            let header = xmf_mp4::MovieHeader::new(video);
            let mut muxer = xmf_mp4::Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
            for (time_ns, is_key_frame, data) in &packets {
                let frame = xmf_mp4::Frame::video(*time_ns, *is_key_frame, data);
                muxer.write_frame(frame).unwrap();
            }
            let end_ns = u64::from(PICTURES * STEP_MS) * MS;
            return TempFile::with(&name, muxer.finalize_at(end_ns).unwrap().get_ref());
        }
        let mut header = SegmentHeader::new("test");
        let track = webm_track(self.codec, Dimensions::new(width, height), &packets[0].2, self.colors).unwrap();
        let track = header.add_track(track).unwrap();
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        for (time_ns, is_key_frame, data) in &packets {
            let frame = Frame {
                track,
                timestamp_ns: *time_ns,
                is_keyframe: *is_key_frame,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).unwrap();
        }
        TempFile::with(&name, muxer.finalize().unwrap().get_ref())
    }
}

/// Encodes the second group again, or everything with another codec.
struct Copy {
    codec: VideoCodec,
    is_conversion: bool,
    key_frame_interval: Option<Duration>,
    max_quantizer: Option<u8>,
    /// Settings of the last encoder.
    settings: Option<EncoderSettings>,
}

impl Copy {
    fn second_group(codec: VideoCodec) -> Self {
        Self {
            codec,
            is_conversion: false,
            key_frame_interval: None,
            max_quantizer: None,
            settings: None,
        }
    }

    fn conversion(codec: VideoCodec) -> Self {
        Self {
            is_conversion: true,
            ..Self::second_group(codec)
        }
    }

    fn run(&mut self, input: &Path) -> (TempFile, Result<Summary, RewriteError>) {
        let name = input.file_name().unwrap().to_str().unwrap();
        let output = TempFile(input.with_file_name(format!("{name}-to-{}", self.codec)));
        let result = rewrite_file(input, &output.0, self);
        (output, result)
    }
}

impl Rewrite for Copy {
    fn needs_encoding(&mut self, group: &Group) -> bool {
        self.is_conversion || group.start_ns == u64::from(KEY_FRAMES * STEP_MS) * MS
    }

    fn keeps_encoder(&self) -> bool {
        self.is_conversion
    }

    fn create_encoder(
        &mut self,
        group: &Group,
        format: &PictureFormat,
    ) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        let mut settings = EncoderSettings::for_copy(self.codec, format, group.bitrate(), group.frame_rate())?;
        if self.is_conversion {
            settings.colors = format.known_colors();
        }
        if self.max_quantizer.is_some() {
            settings.max_quantizer = self.max_quantizer;
        }
        self.settings = Some(settings);
        let encoder = CopyEncoder::new(self.codec, settings, self.key_frame_interval)?;
        Ok(Box::new(encoder))
    }

    fn header(&mut self, header: FileHeader, packet: &[u8]) -> Result<FileHeader, RewriteError> {
        if !self.is_conversion {
            return Ok(header);
        }
        let settings = self.settings.unwrap();
        let size = Dimensions::new(settings.width, settings.height);
        Ok(match webm_track(self.codec, size, packet, settings.colors) {
            Some(track) => {
                let mut header = SegmentHeader::new("test");
                header.add_track(track).unwrap();
                FileHeader::WebM(Box::new(header))
            }
            None => {
                let mut video = xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264);
                video.colour = settings.colors.to_mp4();
                FileHeader::Mp4(xmf_mp4::MovieHeader::new(video))
            }
        })
    }

    fn change(&mut self, _: &mut PictureBuffer, _: Range<u64>) {}
}

/// Decoded picture.
struct Decoded {
    time_ns: u64,
    size: (u32, u32),
    chroma: ChromaFormat,
    /// Of the stream only.
    colors: Colors,
    luma: Vec<u8>,
}

fn decode(path: &Path) -> Vec<Decoded> {
    let mut file = VideoFile::open(path).unwrap();
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    let mut pictures = Vec::new();
    let mut take = |decoder: &mut VideoDecoder| {
        while let Some(picture) = decoder.next_picture() {
            let plane = picture.planes[0];
            let rows = plane.data.chunks(plane.stride).take(picture.height as usize);
            pictures.push(Decoded {
                time_ns: picture.time_ns,
                size: (picture.width, picture.height),
                chroma: picture.chroma,
                colors: picture.colors,
                luma: rows.flat_map(|row| &row[..picture.width as usize]).copied().collect(),
            });
        }
    };
    while let Some(packet) = file.next_packet().unwrap() {
        decoder.decode(packet.data, packet.time_ns).unwrap();
        take(&mut decoder);
    }
    decoder.flush();
    take(&mut decoder);
    pictures
}

/// Returns the time, whether it is a key frame, and the data of each picture.
fn packets(path: &Path) -> Vec<(u64, bool, Vec<u8>)> {
    let mut file = VideoFile::open(path).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = file.next_packet().unwrap() {
        packets.push((packet.time_ns, packet.is_key_frame, packet.data.to_vec()));
    }
    packets
}

/// Mean square of the differences.
fn error(left: &[u8], right: &[u8]) -> f64 {
    assert_eq!(left.len(), right.len());
    let sum: f64 = left
        .iter()
        .zip(right)
        .map(|(left, right)| f64::from(left.abs_diff(*right)).powi(2))
        .sum();
    sum / left.len() as f64
}

#[test]
fn a_group_is_encoded_like_the_others() {
    let colors = [Colors::SCREEN]
        .into_iter()
        .chain([ColorRange::Studio, ColorRange::Full].map(|range| Colors {
            matrix: BT601,
            range: Some(range),
        }));
    for (index, colors) in colors.enumerate() {
        for codec in codecs() {
            let input = Source {
                colors,
                ..Source::new(codec)
            }
            .save(&format!("group-{index}"));
            let (output, result) = Copy::second_group(codec).run(&input.0);
            assert_eq!(result.unwrap().encoded_pictures, KEY_FRAMES.into(), "{codec}");
            let (before, after) = (packets(&input.0), packets(&output.0));
            assert_eq!(before[..10], after[..10], "{codec}");
            assert_eq!(before[20..], after[20..], "{codec}");
            for (before, after) in decode(&input.0).iter().zip(decode(&output.0)) {
                assert_eq!(before.time_ns, after.time_ns, "{codec}");
                assert_eq!(before.size, after.size, "{codec}");
                assert_eq!(before.colors, after.colors, "{codec}");
                if codec != VideoCodec::Vp8 {
                    assert_eq!(before.colors, colors, "{codec}");
                }
                let error = error(&before.luma, &after.luma);
                assert!(error < 40.0, "{codec} at {}: {error}", before.time_ns);
            }
            // The encoder does not measure its speed.
            let (again, result) = Copy::second_group(codec).run(&input.0);
            result.unwrap();
            assert_eq!(packets(&again.0), after, "{codec}");
        }
    }
}

#[test]
fn a_conversion_keeps_the_colors_and_has_key_frames() {
    let colors = Colors {
        matrix: BT601,
        range: Some(ColorRange::Studio),
    };
    for from in codecs() {
        let input = Source {
            colors,
            ..Source::new(from)
        }
        .save("convert");
        for to in codecs() {
            let mut copy = Copy::conversion(to);
            copy.key_frame_interval = Some(Duration::from_millis(500));
            let (output, result) = copy.run(&input.0);
            assert_eq!(result.unwrap().encoded_pictures, PICTURES.into(), "{from} to {to}");
            assert_eq!(
                VideoFile::open(&output.0).unwrap().track().colors,
                colors,
                "{from} to {to}"
            );
            let keys: Vec<_> = packets(&output.0)
                .iter()
                .filter(|packet| packet.1)
                .map(|packet| packet.0)
                .collect();
            assert!(
                keys.windows(2).all(|pair| pair[1] - pair[0] <= 500 * MS),
                "{from} to {to}: {keys:?}"
            );
            assert!(keys.len() >= 6, "{from} to {to}: {keys:?}");
            // This encoder adds one when the whole picture changes, which is always so here.
            assert!(keys.len() < 12 || to == VideoCodec::H264, "{from} to {to}: {keys:?}");
            for (before, after) in decode(&input.0).iter().zip(decode(&output.0)) {
                assert_eq!(before.time_ns, after.time_ns, "{from} to {to}");
                let error = error(&before.luma, &after.luma);
                assert!(error < 40.0, "{from} to {to} at {}: {error}", before.time_ns);
            }
        }
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn an_odd_size_becomes_even_for_h264() {
    let size = Size { width: 97, height: 65 };
    let input = Source {
        size,
        ..Source::new(VideoCodec::Vp9)
    }
    .save("odd");
    let (output, result) = Copy::conversion(VideoCodec::H264).run(&input.0);
    result.unwrap();
    for (before, after) in decode(&input.0).iter().zip(decode(&output.0)) {
        assert_eq!((before.size, after.size), ((97, 65), (98, 66)));
        let cut: Vec<u8> = after
            .luma
            .chunks(98)
            .take(65)
            .flat_map(|row| &row[..97])
            .copied()
            .collect();
        assert!(error(&before.luma, &cut) < 40.0);
        // The last column and row are repeated, not black.
        assert!(after.luma[65 * 98..]
            .iter()
            .zip(&after.luma[64 * 98..])
            .all(|(a, b)| a.abs_diff(*b) < 60));
    }
    let (output, result) = Copy::conversion(VideoCodec::Vp8).run(&input.0);
    result.unwrap();
    assert_eq!(decode(&output.0)[0].size, (97, 65));
}

#[test]
fn full_chroma_is_kept_by_vp9_only() {
    let input = Source {
        chroma: Chroma::I444,
        ..Source::new(VideoCodec::Vp9)
    }
    .save("chroma");
    let (output, result) = Copy::second_group(VideoCodec::Vp9).run(&input.0);
    result.unwrap();
    assert!(decode(&output.0)
        .iter()
        .all(|picture| picture.chroma == ChromaFormat::I444));
    for to in [VideoCodec::Vp8, VideoCodec::Av1, VideoCodec::H264] {
        let (output, result) = Copy::conversion(to).run(&input.0);
        let error = result.unwrap_err();
        assert!(
            matches!(error, RewriteError::Encode(EncodeError::Unsupported(_))),
            "{error:?}"
        );
        assert!(!output.0.exists());
    }
}

#[test]
fn the_highest_quantizer_limits_the_loss() {
    for (codec, limits) in [
        (VideoCodec::Vp8, [15, 60]),
        (VideoCodec::Vp9, [15, 60]),
        (VideoCodec::Av1, [60, 255]),
        (VideoCodec::H264, [15, 45]),
    ] {
        if !codec.is_supported() {
            continue;
        }
        let input = Source::new(codec).save("quantizer");
        let errors = limits.map(|limit| {
            let mut copy = Copy::second_group(codec);
            copy.max_quantizer = Some(limit);
            let (output, result) = copy.run(&input.0);
            result.unwrap();
            let (before, after) = (decode(&input.0), decode(&output.0));
            let group = before.iter().zip(&after).skip(10).take(10);
            group
                .map(|(before, after)| error(&before.luma, &after.luma))
                .fold(0.0, f64::max)
        });
        assert!(errors[0] < 20.0, "{codec}: {errors:?}");
        assert!(errors[0] <= errors[1], "{codec}: {errors:?}");
    }
}

#[test]
fn the_number_of_threads_does_not_change_the_packets() {
    // Large enough for several tiles in AV1.
    let size = Size {
        width: 640,
        height: 360,
    };
    let packets = |codec, threads, tile_threads| {
        let settings = EncoderSettings {
            threads,
            tile_threads,
            is_live: false,
            ..EncoderSettings::screen(640, 360, 10, 5)
        };
        let mut encoder = VideoEncoder::new(codec, settings).unwrap();
        let mut input = EncoderInput::new(size).unwrap();
        (0..3)
            .map(|index| {
                let data = screen(size, index);
                let stride = size.width * 4;
                assert!(input.update_all(Plane { data: &data, stride }, size));
                let time = i64::from(index * STEP_MS);
                let packet = encoder.encode(&input, time, STEP_MS.into(), index == 0);
                packet.unwrap().unwrap().data.to_vec()
            })
            .collect::<Vec<_>>()
    };
    for codec in codecs() {
        let one = packets(codec, Some(1), Some(4));
        for threads in [Some(3), Some(8), None] {
            assert!(one == packets(codec, threads, Some(4)), "{codec}, {threads:?}");
        }
        // Other tiles give other packets, so the pictures of this test have some.
        let is_same = one == packets(codec, Some(1), Some(1));
        assert_eq!(is_same, codec != VideoCodec::Av1, "{codec}");
    }
}

#[test]
fn settings_that_a_codec_does_not_have_are_refused() {
    let settings = EncoderSettings::screen(64, 48, 10, 5);
    for codec in codecs() {
        let is_supported = |settings| match VideoEncoder::new(codec, settings) {
            Ok(_) => true,
            Err(error) => {
                assert!(matches!(error, EncodeError::Unsupported(_)), "{codec}: {error:?}");
                false
            }
        };
        assert!(is_supported(settings));
        assert!(!is_supported(EncoderSettings { width: 0, ..settings }));
        // Red, green and blue.
        let colors = Colors {
            matrix: 0,
            ..Colors::SCREEN
        };
        assert_eq!(
            is_supported(EncoderSettings { colors, ..settings }),
            codec == VideoCodec::Vp8,
            "{codec}"
        );
        // AV1 has another scale, in which 0 means without loss.
        let max_quantizer = Some(if codec == VideoCodec::Av1 { 0 } else { 64 });
        assert!(
            !is_supported(EncoderSettings {
                max_quantizer,
                ..settings
            }),
            "{codec}"
        );
    }
}
