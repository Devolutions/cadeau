//! Converts recordings between all the codecs.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]

mod recordings;

use core::ops::ControlFlow;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use recordings::{
    codecs, containers, encode, level, recording, webm_header, TempFile, HEIGHT, PICTURES, STEP_NS, WIDTH,
};
use xmf_color::{ChromaFormat, Plane, Range, Size};
use xmf_media::{
    webm_track, Chroma, Colors, Container, Converter, ConverterSettings, EncodeError, EncoderInput, EncoderSettings,
    Losses, MaxSize, Picture, Preview, PreviewMode, RedactArea, RedactStyle, Redactor, RewriteError, StillFinder,
    VideoCodec, VideoDecoder, VideoEncoder, VideoFile,
};
use xmf_webm::{
    Chapter, CodecId, Dimensions, Frame, Muxer, Packet, Reader, SegmentHeader, Tag, TextKind, Track, TrackNumber,
    TrackSettings,
};

/// Picture of a file: its time, its size, its first pixel, and the average of all, in BGR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shown {
    time_ns: u64,
    size: (u32, u32),
    color: [u8; 3],
    average: [u8; 3],
}

fn is_near(a: [u8; 3], b: [u8; 3], limit: u8) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= limit)
}

/// Decodes a file. All of it must be right.
fn pictures(path: &Path) -> Vec<Shown> {
    let mut file = VideoFile::open(path).unwrap();
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    decoder.set_colors(file.track().colors);
    let mut pictures = Vec::new();
    let mut take = |decoder: &mut VideoDecoder| {
        while let Some(picture) = decoder.next_picture() {
            let stride = picture.width as usize * Picture::BYTES_PER_PIXEL;
            let mut pixels = vec![0; stride * picture.height as usize];
            picture.to_bgra(&mut pixels, stride).unwrap();
            pictures.push(Shown {
                time_ns: picture.time_ns,
                size: (picture.width, picture.height),
                color: [pixels[0], pixels[1], pixels[2]],
                average: [0, 1, 2].map(|channel| {
                    let sum: usize = pixels.iter().skip(channel).step_by(4).copied().map(usize::from).sum();
                    (sum / (pixels.len() / 4)) as u8
                }),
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

/// Converts a file with the default settings.
fn convert(input: &Path, output: &Path, codec: VideoCodec) -> Result<Converter, RewriteError> {
    convert_to(input, output, codec, None)
}

fn convert_to(
    input: &Path,
    output: &Path,
    codec: VideoCodec,
    container: Option<Container>,
) -> Result<Converter, RewriteError> {
    let mut settings = ConverterSettings::new(codec);
    settings.container = container;
    let mut converter = Converter::open(input).unwrap();
    converter.run(output, settings, |_| ControlFlow::Continue(()))?;
    Ok(converter)
}

#[test]
fn the_name_tells_the_format() {
    use Container::{Matroska, Mp4, WebM};

    let input = TempFile::with("format", &recording(VideoCodec::Vp8));
    let names = [
        ("a.webm", Some(WebM)),
        ("a.WebM", Some(WebM)),
        ("a.mp4", Some(Mp4)),
        ("a.M4V", Some(Mp4)),
        ("a.mkv", Some(Matroska)),
        ("a.MKV", Some(Matroska)),
        ("a.mp4.part", None),
        ("mp4", None),
    ];
    for codec in codecs() {
        let usual = if codec == VideoCodec::H264 { Mp4 } else { WebM };
        assert_eq!(Container::for_output(None, codec), usual);
        for (name, format) in names {
            let output = TempFile::new(&format!("format-{codec}-{name}"));
            for option in [None, Some(WebM), Some(Mp4), Some(Matroska)] {
                let expected = option.or(format).unwrap_or(usual);
                let result = convert_to(&input.0, &output.0, codec, option);
                if codec == VideoCodec::H264 && expected == WebM {
                    assert!(matches!(result, Err(RewriteError::Container)), "{codec}, {name}");
                    assert!(!output.0.exists());
                    continue;
                }
                result.unwrap();
                let mut file = fs::File::open(&output.0).unwrap();
                let has_matroska_type = Reader::new(&file).is_ok_and(|reader| reader.is_matroska());
                assert_eq!(has_matroska_type, expected == Matroska, "{codec}, {name}");
                let detected = if expected == Mp4 { Mp4 } else { WebM };
                assert_eq!(Container::detect(&mut file).unwrap(), detected, "{codec}, {name}");
                drop(file);
                fs::remove_file(&output.0).unwrap();
            }
        }
    }
}

#[test]
fn new_mp4_files_work_as_recordings() {
    let input = TempFile::with("mp4-input", &recording(VideoCodec::Vp8));
    for codec in codecs() {
        let path = TempFile::new(&format!("mp4-{codec}.mp4"));
        convert(&input.0, &path.0, codec).unwrap();
        let shown = pictures(&path.0);
        assert_eq!(shown.len(), PICTURES.into(), "{codec}");

        let mut preview = Preview::open(&path.0).unwrap();
        assert_eq!(preview.file().track().codec, codec);
        for index in [13, 2] {
            let picture = preview.picture(shown[index].time_ns, PreviewMode::Exact, MaxSize::default());
            assert_eq!(
                picture.unwrap().data[..3],
                shown[index].color,
                "{codec}, picture {index}"
            );
        }
        assert!(StillFinder::new().find(&path.0).unwrap().still.is_empty(), "{codec}");

        // The areas are in a group that is encoded again, next to others that are copied.
        let mut redactor = Redactor::open(&path.0).unwrap();
        let hidden = 7..=8;
        redactor
            .add_area(&RedactArea {
                x: 0,
                y: 0,
                width: WIDTH / 2,
                height: HEIGHT,
                start_ns: shown[7].time_ns + 101_000_000,
                end_ns: shown[8].time_ns + 1,
                picture_size: None,
                style: RedactStyle::Black,
            })
            .unwrap();
        let copy = TempFile::new(&format!("mp4-{codec}-hidden"));
        redactor.run(&copy.0, |_| ControlFlow::Continue(())).unwrap();
        let mut file = fs::File::open(&copy.0).unwrap();
        assert_eq!(Container::detect(&mut file).unwrap(), Container::Mp4, "{codec}");
        assert_eq!(VideoFile::open(&copy.0).unwrap().track().codec, codec);
        let copied = pictures(&copy.0);
        assert_eq!(copied.len(), shown.len(), "{codec}");
        for (index, (copied, original)) in copied.iter().zip(&shown).enumerate() {
            // The first pixel is in the area, which is half of the picture.
            let (color, average) = if hidden.contains(&index) {
                ([0; 3], original.average.map(|value| value / 2))
            } else {
                (original.color, original.average)
            };
            assert_eq!(copied.time_ns, original.time_ns);
            assert!(is_near(copied.color, color, 6), "{codec}, picture {index}: {copied:?}");
            assert!(
                is_near(copied.average, average, 6),
                "{codec}, picture {index}: {copied:?}"
            );
        }
    }
}

/// Returns the files whose name starts with the one of `path`.
fn files_like(path: &Path) -> Vec<String> {
    let start = path.file_name().unwrap().to_str().unwrap();
    let names = fs::read_dir(path.parent().unwrap()).unwrap();
    let mut names: Vec<_> = names
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(start))
        .collect();
    names.sort();
    names
}

/// How the plain pictures of a test are stored.
#[derive(Clone, Copy)]
struct Format {
    chroma: Chroma,
    /// Colors that the stream tells. The samples always have those of a screen.
    stream: Colors,
    /// Colors that the file tells.
    file: Colors,
}

const SCREEN: Format = Format {
    chroma: Chroma::I420,
    stream: Colors::SCREEN,
    file: Colors::SCREEN,
};

/// Makes a recording of plain pictures of any size and color, with their times in milliseconds.
fn plain_recording(codec: VideoCodec, format: Format, pictures: &[(u64, (u32, u32), [u8; 3])]) -> Vec<u8> {
    let mut encoder: Option<(VideoEncoder, (u32, u32))> = None;
    let mut packets = Vec::new();
    for (time_ms, size, color) in pictures {
        let is_new = encoder.as_ref().map_or(true, |(_, last)| last != size);
        if is_new {
            let settings = EncoderSettings {
                bitrate: 2000,
                chroma: format.chroma,
                colors: format.stream,
                ..EncoderSettings::screen(size.0, size.1, 10, 10)
            };
            encoder = Some((VideoEncoder::new(codec, settings).unwrap(), *size));
        }
        let size = Size {
            width: size.0 as usize,
            height: size.1 as usize,
        };
        let mut input = EncoderInput::with_chroma(size, format.chroma).unwrap();
        let pixels = [color[0], color[1], color[2], 255].repeat(size.width * size.height);
        let frame = Plane {
            data: &pixels,
            stride: size.width * 4,
        };
        assert!(input.update_all(frame, size));
        let (encoder, _) = encoder.as_mut().unwrap();
        let time = i64::try_from(*time_ms).unwrap();
        let packet = encoder.encode(&input, time, 10, is_new).unwrap().unwrap();
        packets.push((*time_ms * 1_000_000, packet.is_key_frame, packet.data.to_vec()));
    }

    let (width, height) = pictures[0].1;
    let track = webm_track(codec, Dimensions { width, height }, &packets[0].2, format.file).unwrap();
    let mut header = SegmentHeader::new("test");
    let track = header.add_track(track).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (timestamp_ns, is_keyframe, data) in &packets {
        let frame = Frame {
            track,
            timestamp_ns: *timestamp_ns,
            is_keyframe: *is_keyframe,
            discard_padding_ns: None,
            data,
        };
        muxer.write_frame(frame).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

#[test]
fn every_codec_becomes_every_codec() {
    for from in codecs() {
        let input = TempFile::with(&format!("convert-{from}"), &recording(from));
        let duration_ns = VideoFile::open(&input.0).unwrap().duration_ns();
        for to in codecs() {
            let output = TempFile::new(&format!("convert-{from}-to-{to}"));
            let mut parts = Vec::new();
            let mut converter = Converter::open(&input.0).unwrap();
            for container in containers(to) {
                assert_eq!(converter.losses(to, container), Losses::default());
            }
            let result = converter.run(&output.0, ConverterSettings::new(to), |progress| {
                parts.push((progress.done, progress.total));
                ControlFlow::Continue(())
            });
            result.unwrap();
            assert_eq!(converter.lost_pictures(), 0);

            assert_eq!(parts[0].0, 0);
            let (done, total) = parts[parts.len() - 1];
            assert_eq!(done, total);
            assert!(parts
                .windows(2)
                .all(|pair| pair[0].0 <= pair[1].0 && pair[0].1 == total));

            let file = VideoFile::open(&output.0).unwrap();
            assert_eq!(file.track().codec, to);
            // MP4 has another unit.
            let difference = file.duration_ns().unwrap().abs_diff(duration_ns.unwrap());
            assert!(difference < 100_000, "{from} to {to}: {difference} ns");
            let shown = pictures(&output.0);
            assert_eq!(shown.len(), usize::from(PICTURES), "{from} to {to}");
            for (index, picture) in (0..PICTURES).zip(&shown) {
                assert_eq!(picture.time_ns, u64::from(index) * STEP_NS, "{from} to {to}");
                assert_eq!(picture.size, (WIDTH, HEIGHT));
                assert!(
                    is_near(picture.color, [level(index); 3], 8),
                    "{from} to {to}: {picture:?}"
                );
            }
        }
    }
}

#[test]
fn key_frames_follow_the_interval() {
    // The pictures are nearly the same, since the encoders can add key frames when everything changes.
    let frames: Vec<_> = (0..20)
        .map(|index| (index * 200, (WIDTH, HEIGHT), [100 + index as u8; 3]))
        .collect();
    let data = plain_recording(VideoCodec::Vp8, SCREEN, &frames);
    for codec in codecs() {
        let input = TempFile::with(&format!("interval-{codec}"), &data);
        let output = TempFile::new(&format!("interval-{codec}-out"));
        for (interval, expected) in [(10_000, 1), (1000, 4), (400, 10), (1, 20)] {
            let mut settings = ConverterSettings::new(codec);
            settings.key_frame_interval = interval;
            let mut converter = Converter::open(&input.0).unwrap();
            converter
                .run(&output.0, settings, |_| ControlFlow::Continue(()))
                .unwrap();
            let mut file = VideoFile::open(&output.0).unwrap();
            let mut count = 0;
            while let Some(packet) = file.next_packet().unwrap() {
                count += u32::from(packet.is_key_frame);
            }
            assert_eq!(count, expected, "{codec}, {interval} ms");
        }
    }
}

/// WebM file with everything that a recording can have.
fn full_recording(codec: VideoCodec) -> Vec<u8> {
    let packets = encode(codec);
    let (mut header, video) = webm_header(codec, &packets[0].data);
    let sound = header.add_track(Track::audio(CodecId::Opus, 48000.0, 2)).unwrap();
    let mut events = Track::text(TextKind::Metadata);
    events.name = Some(b"events".to_vec());
    let events = header.add_track(events).unwrap();
    let mut other = header.tracks[0].clone();
    other.name = Some(b"other".to_vec());
    other.uid = None;
    let other = header.add_track(other).unwrap();
    header.title = Some(b"A title".to_vec());
    header.tags = vec![Tag::new("USER", "somebody"), Tag::new("NUMBER_OF_BYTES", "1234")];
    header.chapters = vec![Chapter::new(0, "Start"), Chapter::new(STEP_NS * 3, "Middle")];

    let mut frames = Vec::new();
    for packet in &packets {
        for track in [video, other] {
            frames.push((packet.time_ns, track, packet.is_key_frame, packet.data.clone()));
        }
    }
    for index in 0..u64::from(PICTURES) * 10 {
        frames.push((index * 20_000_000, sound, true, vec![0xf8, 0xff, index as u8]));
    }
    for index in 0..5 {
        let text = format!("\n\nevent {index}").into_bytes();
        frames.push((index * 700_000_000 + 3_000_000, events, true, text));
    }
    frames.sort_by_key(|frame| frame.0);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (timestamp_ns, track, is_keyframe, data) in &frames {
        let mut packet = Packet::new(Frame {
            track: *track,
            timestamp_ns: *timestamp_ns,
            is_keyframe: *is_keyframe,
            discard_padding_ns: None,
            data,
        });
        packet.duration_ns = (*track == events).then_some(1_000_000);
        muxer.write_packet(packet).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

/// Returns all the packets that are not of the first video.
fn other_packets(path: &Path) -> Vec<(TrackNumber, u64, Option<u64>, Vec<u8>)> {
    let mut reader = Reader::new(fs::File::open(path).unwrap()).unwrap();
    let video = reader.header().tracks.iter().position(Track::is_video).unwrap();
    let video = reader.header().track_number(video).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        if packet.frame.track != video {
            let frame = packet.frame;
            packets.push((frame.track, frame.timestamp_ns, packet.duration_ns, frame.data.to_vec()));
        }
    }
    packets.sort_by_key(|packet| (packet.0, packet.1));
    packets
}

#[test]
fn webm_keeps_everything_else() {
    let input = TempFile::with("full", &full_recording(VideoCodec::Vp8));
    let before = Reader::new(fs::File::open(&input.0).unwrap()).unwrap().header().clone();
    for codec in codecs().filter(|codec| *codec != VideoCodec::H264) {
        let output = TempFile::new(&format!("full-{codec}"));
        let converter = convert(&input.0, &output.0, codec).unwrap();
        assert_eq!(converter.losses(codec, Container::WebM), Losses::default());
        assert_eq!(other_packets(&output.0), other_packets(&input.0));
        assert_eq!(pictures(&output.0).len(), usize::from(PICTURES));

        let after = Reader::new(fs::File::open(&output.0).unwrap())
            .unwrap()
            .header()
            .clone();
        assert_eq!(after.title, before.title);
        assert_eq!(after.chapters, before.chapters);
        assert_eq!(after.date_utc_ns, before.date_utc_ns);
        let names =
            |header: &SegmentHeader| -> Vec<_> { header.tracks.iter().map(|track| track.name.clone()).collect() };
        assert_eq!(names(&after), names(&before));
        assert_eq!(after.tracks[1..], before.tracks[1..]);
        assert_eq!(after.tracks[0].uid, before.tracks[0].uid);
        // The other tag told the size of the old video.
        assert_eq!(after.tags, before.tags[..1]);
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn mp4_tells_what_is_lost() {
    let input = TempFile::with("losses", &full_recording(VideoCodec::Vp9));
    let output = TempFile::new("losses-out");
    let converter = convert(&input.0, &output.0, VideoCodec::H264).unwrap();
    let losses = converter.losses(VideoCodec::H264, Container::Mp4);
    assert_eq!(converter.losses(VideoCodec::Av1, Container::Mp4), losses);
    assert_eq!(converter.losses(VideoCodec::Av1, Container::WebM), Losses::default());
    // The sound has no header, so it cannot be decoded. The events and the tag are in the new file.
    let mut expected = Losses::default();
    (expected.sound, expected.chapters, expected.other_video) = (true, true, true);
    assert_eq!(losses, expected);
    assert_eq!(pictures(&output.0).len(), usize::from(PICTURES));
}

#[test]
fn transparency_is_lost() {
    let packets = encode(VideoCodec::Vp8);
    let (mut header, track) = webm_header(VideoCodec::Vp8, &packets[0].data);
    let TrackSettings::Video(video) = &mut header.tracks[0].settings else {
        unreachable!()
    };
    video.has_alpha = true;
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &packets {
        muxer.write_frame(recordings::frame(track, packet)).unwrap();
    }
    let input = TempFile::with("alpha", &muxer.finalize().unwrap().into_inner());
    for codec in codecs() {
        let output = TempFile::new(&format!("alpha-{codec}"));
        let converter = convert(&input.0, &output.0, codec).unwrap();
        for container in containers(codec) {
            assert!(converter.losses(codec, container).transparency);
            let copy = Converter::open(&output.0).unwrap();
            assert!(!copy.losses(codec, container).transparency);
        }
        assert_eq!(pictures(&output.0).len(), usize::from(PICTURES));
    }
}

#[test]
fn sizes_change_as_in_the_recording() {
    let sizes = [(64, 48), (80, 40), (33, 57), (33, 57), (64, 48)];
    let colors = [
        [200, 40, 90],
        [20, 220, 30],
        [60, 60, 230],
        [120, 120, 120],
        [5, 250, 250],
    ];
    let frames: Vec<_> = (0..5).map(|i| (i as u64 * 100, sizes[i], colors[i])).collect();
    for from in codecs().filter(|codec| *codec != VideoCodec::H264) {
        let input = TempFile::with(&format!("sizes-{from}"), &plain_recording(from, SCREEN, &frames));
        for to in codecs() {
            let output = TempFile::new(&format!("sizes-{from}-{to}"));
            for container in containers(to) {
                convert_to(&input.0, &output.0, to, Some(container)).unwrap();
                let shown = pictures(&output.0);
                let expected = [(64, 48), (80, 40), (34, 58), (34, 58), (64, 48)];
                assert_eq!(shown.iter().map(|picture| picture.size).collect::<Vec<_>>(), expected);
                for (picture, (time_ms, _, color)) in shown.iter().zip(&frames) {
                    assert_eq!(picture.time_ns, time_ms * 1_000_000);
                    assert!(
                        is_near(picture.color, *color, 6),
                        "{from} to {to} in {container:?}: {picture:?}, {color:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_first_odd_size_stays_except_with_h264() {
    let frames = [(0, (35, 51), [10, 20, 200]), (100, (35, 51), [200, 20, 10])];
    let input = TempFile::with("odd", &plain_recording(VideoCodec::Vp9, SCREEN, &frames));
    for codec in codecs() {
        let output = TempFile::new(&format!("odd-{codec}"));
        convert(&input.0, &output.0, codec).unwrap();
        let size = if codec == VideoCodec::H264 { (36, 52) } else { (35, 51) };
        assert!(
            pictures(&output.0).iter().all(|picture| picture.size == size),
            "{codec}"
        );
    }
}

/// Returns the format of the first picture, and the colors that the file tells.
fn stored_format(path: &Path) -> (ChromaFormat, Colors, Colors) {
    let mut file = VideoFile::open(path).unwrap();
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    let packet = file.next_packet().unwrap().unwrap();
    decoder.decode(packet.data, 0).unwrap();
    decoder.flush();
    let picture = decoder.next_picture().unwrap();
    (picture.chroma, picture.colors, file.track().colors)
}

#[test]
fn only_vp9_keeps_the_color_of_each_pixel() {
    let frames = [(0, (64, 48), [10, 20, 200]), (100, (64, 48), [200, 220, 10])];
    let format = Format {
        chroma: Chroma::I444,
        ..SCREEN
    };
    let input = TempFile::with("444", &plain_recording(VideoCodec::Vp9, format, &frames));
    for codec in codecs() {
        let output = TempFile::new(&format!("444-{codec}"));
        let converter = convert(&input.0, &output.0, codec).unwrap();
        let is_kept = codec == VideoCodec::Vp9;
        assert!(containers(codec).all(|container| converter.losses(codec, container).colors != is_kept));
        assert_eq!(stored_format(&output.0).0 == ChromaFormat::I444, is_kept, "{codec}");
        for (picture, (_, _, color)) in pictures(&output.0).iter().zip(&frames) {
            assert!(is_near(picture.color, *color, 16), "{codec}: {picture:?}, {color:?}");
        }
    }
}

#[test]
fn colors_stay_as_they_are() {
    let colors = |matrix, range| Colors { matrix, range };
    let (bt601, bt2020) = (colors(6, Some(Range::Studio)), colors(9, Some(Range::Full)));
    let only_range = colors(Colors::UNKNOWN_MATRIX, Some(Range::Studio));
    // Colors of the stream, those of the file, and those of the new file.
    let cases = [
        (VideoCodec::Vp9, bt601, bt601, bt601),
        (VideoCodec::Vp9, bt2020, bt2020, bt2020),
        // The stream is right.
        (VideoCodec::Vp9, bt601, Colors::SCREEN, bt601),
        (VideoCodec::Vp8, Colors::SCREEN, bt601, bt601),
        (VideoCodec::Vp8, Colors::SCREEN, only_range, only_range),
        // As older recordings of this library.
        (VideoCodec::Vp8, Colors::SCREEN, Colors::UNKNOWN, Colors::SCREEN),
    ];
    let frames = [(0, (64, 48), [60, 110, 180]), (100, (64, 48), [150, 80, 90])];
    for (index, (from, stream, file, expected)) in cases.into_iter().enumerate() {
        let format = Format { stream, file, ..SCREEN };
        let input = TempFile::with(&format!("colors-{index}"), &plain_recording(from, format, &frames));
        let before = pictures(&input.0);
        for to in codecs() {
            let output = TempFile::new(&format!("colors-{index}-{to}"));
            convert(&input.0, &output.0, to).unwrap();
            let (_, stream, file) = stored_format(&output.0);
            assert_eq!(file, expected, "case {index} to {to}");
            if to != VideoCodec::Vp8 {
                assert_eq!(stream, expected, "case {index} to {to}");
            }
            for (before, after) in before.iter().zip(pictures(&output.0)) {
                assert!(
                    is_near(before.color, after.color, 6),
                    "case {index} to {to}: {before:?}, {after:?}"
                );
            }
        }
    }
}

#[test]
fn a_picture_can_stay_for_many_hours() {
    const HOUR: u64 = 3_600_000;
    for hours in [6, 14, 30] {
        let times = [0, hours * HOUR, hours * HOUR + 500];
        let frames = times.map(|time| (time, (64, 48), [10, 20, 200]));
        let input = TempFile::with(
            &format!("hours-{hours}"),
            &plain_recording(VideoCodec::Vp8, SCREEN, &frames),
        );
        for codec in codecs() {
            let output = TempFile::new(&format!("hours-{hours}-{codec}"));
            convert(&input.0, &output.0, codec).unwrap();
            let shown: Vec<_> = pictures(&output.0)
                .iter()
                .map(|picture| picture.time_ns / 1_000_000)
                .collect();
            // The first picture comes again every 5 hours, since MP4 cannot have longer ones.
            let mut expected: Vec<_> = (0..hours).step_by(5).map(|hour| hour * HOUR).collect();
            expected.extend(&times[1..]);
            assert_eq!(shown, expected, "{codec}");
        }
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn damaged_times_do_not_take_forever() {
    // Years.
    let frames = [0, 1 << 43, (1 << 43) + 100].map(|time| (time, (64, 48), [10, 20, 200]));
    let input = TempFile::with("years", &plain_recording(VideoCodec::Vp8, SCREEN, &frames));
    let output = TempFile::new("years-out");
    convert(&input.0, &output.0, VideoCodec::Vp9).unwrap();
    assert_eq!(pictures(&output.0).len(), 3);
    let error = convert(&input.0, &output.0, VideoCodec::H264).unwrap_err();
    assert!(matches!(error, RewriteError::Mp4(_)), "{error:?}");
}

/// Puts the pictures of a test file of the AV1 decoder in a WebM file.
fn webm_from_ivf(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../xmf-av1/tests/data")
        .join(name);
    let ivf = fs::read(path).unwrap();
    let number = |at: usize| u32::from_le_bytes(ivf[at..at + 4].try_into().unwrap());
    let size = Dimensions {
        width: number(12) & 0xffff,
        height: number(12) >> 16,
    };
    let mut at = 32;
    let mut muxer = None;
    while at < ivf.len() {
        let end = at + 12 + number(at) as usize;
        let data = &ivf[at + 12..end];
        at = end;
        let is_keyframe = VideoCodec::Av1.is_key_frame(data);
        let (muxer, track, index) = muxer.get_or_insert_with(|| {
            let mut header = SegmentHeader::new("test");
            let track = webm_track(VideoCodec::Av1, size, data, Colors::UNKNOWN).unwrap();
            let track = header.add_track(track).unwrap();
            let muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
            (muxer, track, 0)
        });
        let frame = Frame {
            track: *track,
            timestamp_ns: *index * STEP_NS,
            is_keyframe,
            discard_padding_ns: None,
            data,
        };
        muxer.write_frame(frame).unwrap();
        *index += 1;
    }
    muxer.unwrap().0.finalize().unwrap().into_inner()
}

/// Returns the primaries and the transfer function that a file tells.
fn stored_primaries(path: &Path) -> (u64, u64) {
    let file = fs::File::open(path).unwrap();
    if let Ok(recording) = xmf_mp4::Recording::parse(&file) {
        let colour = recording.colour().unwrap();
        return (colour.primaries.into(), colour.transfer_characteristics.into());
    }
    let reader = Reader::new(file).unwrap();
    let TrackSettings::Video(video) = &reader.header().tracks[0].settings else {
        unreachable!()
    };
    let colour = video.colour.as_ref().unwrap();
    (colour.primaries.unwrap(), colour.transfer_characteristics.unwrap())
}

#[test]
fn primaries_stay_as_they_are() {
    let packets = encode(VideoCodec::Vp8);
    let (mut header, track) = webm_header(VideoCodec::Vp8, &packets[0].data);
    let TrackSettings::Video(video) = &mut header.tracks[0].settings else {
        unreachable!()
    };
    let colour = video.colour.as_mut().unwrap();
    colour.matrix_coefficients = Some(6);
    colour.primaries = Some(5);
    colour.transfer_characteristics = Some(6);
    let write = |header| {
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        for packet in &packets {
            muxer.write_frame(recordings::frame(track, packet)).unwrap();
        }
        muxer.finalize().unwrap().into_inner()
    };
    let input = TempFile::with("primaries", &write(header.clone()));
    for codec in codecs() {
        let output = TempFile::new(&format!("primaries-{codec}"));
        convert(&input.0, &output.0, codec).unwrap();
        assert_eq!(stored_primaries(&output.0), (5, 6), "{codec}");
        // From the new file too, which is MP4 for H.264.
        let again = TempFile::new(&format!("primaries-{codec}-again"));
        convert(&output.0, &again.0, VideoCodec::Vp9).unwrap();
        assert_eq!(stored_primaries(&again.0), (5, 6), "{codec} to VP9");
    }

    // Only AV1 files need them to be shown with the right matrix.
    let TrackSettings::Video(video) = &mut header.tracks[0].settings else {
        unreachable!()
    };
    let colour = video.colour.as_mut().unwrap();
    (colour.primaries, colour.transfer_characteristics) = (None, None);
    let input = TempFile::with("no-primaries", &write(header));
    for (codec, expected) in [
        (VideoCodec::Av1, (6, 6)),
        (VideoCodec::Vp9, (2, 2)),
        (VideoCodec::H264, (2, 2)),
    ] {
        if !codec.is_supported() {
            continue;
        }
        let output = TempFile::new(&format!("no-primaries-{codec}"));
        convert(&input.0, &output.0, codec).unwrap();
        assert_eq!(stored_primaries(&output.0), expected, "{codec}");
    }
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn unusual_samples_are_converted() {
    for (name, is_444, has_losses) in [
        ("i420-10bit-grain.ivf", false, true),
        ("i444-10bit.ivf", true, true),
        ("i444.ivf", true, false),
        ("monochrome.ivf", false, false),
    ] {
        let input = TempFile::with(&format!("samples-{name}"), &webm_from_ivf(name));
        let before = pictures(&input.0);
        for codec in codecs() {
            let output = TempFile::new(&format!("samples-{name}-{codec}"));
            let mut settings = ConverterSettings::new(codec);
            settings.quality = 10;
            let mut converter = Converter::open(&input.0).unwrap();
            converter
                .run(&output.0, settings, |_| ControlFlow::Continue(()))
                .unwrap();
            let is_kept = is_444 && codec == VideoCodec::Vp9;
            assert_eq!(
                converter.losses(codec, Container::Mp4).colors,
                has_losses || (is_444 && !is_kept),
                "{name}, {codec}"
            );
            assert_eq!(
                stored_format(&output.0).0 == ChromaFormat::I444,
                is_kept,
                "{name}, {codec}"
            );
            let after = pictures(&output.0);
            assert_eq!(after.len(), before.len());
            for (before, after) in before.iter().zip(after) {
                assert_eq!((before.time_ns, before.size), (after.time_ns, after.size));
                assert!(
                    is_near(before.average, after.average, 4),
                    "{name}, {codec}: {before:?}, {after:?}"
                );
            }
        }
    }
}

/// The copy could not have these pictures, so nothing is written, and the work does not even start.
#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn more_than_8_bits_are_refused_before_the_redaction_starts() {
    let input = TempFile::with("redact-10bit", &webm_from_ivf("i420-10bit-grain.ivf"));
    let output = TempFile::new("redact-10bit-out");
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor
        .add_area(&RedactArea {
            width: 8,
            height: 8,
            end_ns: u64::MAX,
            ..RedactArea::default()
        })
        .unwrap();
    let mut calls = 0;
    let result = redactor.run(&output.0, |_| {
        calls += 1;
        ControlFlow::Continue(())
    });
    let Err(xmf_media::RedactError::Rewrite(RewriteError::Encode(error))) = result else {
        panic!("{result:?}");
    };
    assert!(matches!(error, EncodeError::Unsupported(_)), "{error:?}");
    assert_eq!(calls, 0);
    assert!(files_like(&output.0).is_empty());
}

#[test]
fn a_size_that_the_codec_does_not_have_is_an_error() {
    let frames = [(0, (8, 8), [10, 20, 200])];
    let input = TempFile::with("small", &plain_recording(VideoCodec::Vp8, SCREEN, &frames));
    let output = TempFile::new("small-out");
    let error = convert(&input.0, &output.0, VideoCodec::H264).unwrap_err();
    assert!(
        matches!(error, RewriteError::Encode(EncodeError::Unsupported(_))),
        "{error:?}"
    );
    assert_eq!(files_like(&output.0), [""; 0]);
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn cancelling_leaves_the_old_file() {
    let input = TempFile::with("cancel", &recording(VideoCodec::Vp8));
    let output = TempFile::with("cancel-out", b"old");
    let mut converter = Converter::open(&input.0).unwrap();
    // The first call and the last one.
    for is_first in [true, false] {
        let result = converter.run(&output.0, ConverterSettings::new(VideoCodec::Av1), |progress| {
            if is_first || progress.done == progress.total {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        assert!(matches!(result, Err(RewriteError::Cancelled)));
        assert_eq!(fs::read(&output.0).unwrap(), b"old");
        assert_eq!(files_like(&output.0).len(), 1);
    }
    // The same converter still works, and replaces the file.
    let settings = ConverterSettings::new(VideoCodec::Av1);
    converter
        .run(&output.0, settings, |_| ControlFlow::Continue(()))
        .unwrap();
    assert_eq!(pictures(&output.0).len(), usize::from(PICTURES));
}

#[test]
fn the_output_is_not_the_input() {
    for codec in [VideoCodec::Vp8, VideoCodec::H264] {
        let data = recording(codec);
        let input = TempFile::with(&format!("same-{codec}"), &data);
        let folder = input.0.parent().unwrap();
        let other_name = folder.join(".").join(input.0.file_name().unwrap());
        for output in [&input.0, &other_name] {
            assert!(convert(&input.0, output, VideoCodec::Vp9).is_err());
            assert_eq!(fs::read(&input.0).unwrap(), data);
        }
        assert_eq!(files_like(&input.0).len(), 1);
    }
}

#[test]
fn damaged_pictures_are_left_out() {
    for codec in codecs() {
        let mut data = recording(codec);
        // The 7th picture, between the key frames 5 and 10.
        let whole = TempFile::with(&format!("damaged-{codec}-good"), &data);
        let mut packets = Vec::new();
        let mut file = VideoFile::open(&whole.0).unwrap();
        while let Some(packet) = file.next_packet().unwrap() {
            let mut data = packet.data;
            if codec == VideoCodec::H264 {
                // MP4 has no start codes, so only what follows the last one is the same there.
                let start_code = data.windows(3).rposition(|part| part == [0, 0, 1]).unwrap();
                data = &data[start_code + 3..];
            }
            packets.push(data.to_vec());
        }
        let good = pictures(&whole.0);
        let find = |data: &[u8], packet: &[u8]| data.windows(packet.len()).position(|part| part == packet).unwrap();
        // Another packet can have the same bytes, but not the key frame.
        let key_frame = find(&data, &packets[5]);
        let packet = &packets[7];
        let at = key_frame + find(&data[key_frame..], packet);
        // The first byte stays, since it tells what the rest is.
        for byte in &mut data[at + 1..at + packet.len()] {
            *byte = 0xff;
        }
        let input = TempFile::with(&format!("damaged-{codec}"), &data);
        for to in codecs() {
            let output = TempFile::new(&format!("damaged-{codec}-{to}"));
            let converter = convert(&input.0, &output.0, to).unwrap();
            assert_eq!(converter.lost_pictures(), 3, "{codec} to {to}");
            let times: Vec<_> = pictures(&output.0).iter().map(|picture| picture.time_ns).collect();
            let expected: Vec<_> = good.iter().map(|picture| picture.time_ns).collect();
            assert_eq!(times, [&expected[..7], &expected[10..]].concat(), "{codec} to {to}");
        }
    }
}

/// Each picture needs the one before it, so the order in the file is the right one.
#[test]
fn a_time_that_goes_back_does_not_change_the_order() {
    for codec in codecs().filter(|codec| *codec != VideoCodec::H264) {
        let mut data = recording(codec);
        let whole = TempFile::with(&format!("times-{codec}-good"), &data);
        let mut good = pictures(&whole.0);
        // The 8th picture gets the time of the 6th one, which starts a cluster: it is then at 0 from it.
        let mut file = VideoFile::open(&whole.0).unwrap();
        let mut at = 0;
        for index in 0..8 {
            let packet = file.next_packet().unwrap().unwrap().data;
            at += data[at..]
                .windows(packet.len())
                .position(|part| part == packet)
                .unwrap();
            if index == 7 {
                // The time comes before the flags and the data.
                data[at - 3..at - 1].fill(0);
            }
            at += packet.len();
        }
        let input = TempFile::with(&format!("times-{codec}"), &data);
        // It replaces the 7th one.
        good[7].time_ns = good[6].time_ns;
        good.remove(6);
        for to in codecs() {
            let output = TempFile::new(&format!("times-{codec}-{to}"));
            let converter = convert(&input.0, &output.0, to).unwrap();
            assert_eq!(converter.lost_pictures(), 0, "{codec} to {to}");
            let copy = pictures(&output.0);
            assert_eq!(copy.len(), good.len(), "{codec} to {to}");
            for (copy, good) in copy.iter().zip(&good) {
                assert_eq!(copy.time_ns, good.time_ns, "{codec} to {to}");
                assert!(
                    is_near(copy.average, good.average, 6),
                    "{codec} to {to}: {copy:?}, {good:?}"
                );
            }
        }
    }
}

#[test]
fn random_damage_gives_a_right_file_or_nothing() {
    let mut state = 0x9e37_79b9u32;
    let mut random = |limit: usize| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as usize % limit
    };
    let to: Vec<_> = codecs().collect();
    let mut right = 0;
    for codec in codecs() {
        let data = if codec == VideoCodec::H264 {
            recording(codec)
        } else {
            full_recording(codec)
        };
        for round in 0..40 {
            let mut data = data.clone();
            for _ in 0..=random(8) {
                let at = random(data.len());
                data[at] = random(256) as u8;
            }
            if round % 4 == 0 {
                data.truncate(random(data.len()));
            }
            let input = TempFile::with("random", &data);
            let output = TempFile::new("random-out");
            let Ok(mut converter) = Converter::open(&input.0) else {
                continue;
            };
            let settings = ConverterSettings::new(to[random(to.len())]);
            let result = converter.run(&output.0, settings, |_| ControlFlow::Continue(()));
            assert_eq!(files_like(&output.0).len(), usize::from(result.is_ok()));
            if result.is_ok() {
                // Without a conversion of the colors: damaged ones stay as they are.
                assert_ne!(stored_format(&output.0).0, ChromaFormat::I422);
                right += 1;
            }
        }
    }
    assert!(right > 40, "only {right} were converted");
}
