//! Tests of the movies that are made from packets.

use std::io::{self, Cursor};

use xmf_mp4::file::{
    AudioSettings, BuildError, CleanAperture, CodecName, ContentLight, Cue, CueDecoder, CutStart, FormatError, Layout,
    MasteringDisplay, MediaKind, MovieBuilder, NewPacket, NewTrack, PcmFormat, Reader, StereoLayout, TrackFormat,
    VideoSettings,
};
use xmf_mp4::{Colour, Dimensions};

use crate::reader::{packets, read};

const SIZE: Dimensions = Dimensions::new(320, 240);

/// Version 1, and a parameter set of one byte.
const AVCC: &[u8] = &[1, 66, 0, 30, 0xFF, 0xE1, 0, 1, 0x67, 0];

fn video(codec: CodecName, config: Option<&[u8]>) -> TrackFormat {
    TrackFormat::video(codec, config.map(<[u8]>::to_vec), VideoSettings::new(SIZE))
}

fn audio(codec: CodecName, config: Option<&[u8]>, channels: u32, rate: f64) -> TrackFormat {
    TrackFormat::audio(codec, config.map(<[u8]>::to_vec), AudioSettings::new(channels, rate))
}

fn write(builder: MovieBuilder, input: &[u8], layout: Layout) -> Vec<u8> {
    let mut movie = builder.finish(Cursor::new(input)).expect("the packets are valid");
    movie.write(Vec::new(), layout).expect("a vector does not fail")
}

fn layouts() -> [Layout; 3] {
    [
        Layout::IndexFirst,
        Layout::IndexLast,
        Layout::Fragments { min_duration_ns: 0 },
    ]
}

/// Adds frames whose times are given in the order of decoding. The ones at the positions `keyframes` are key frames.
fn push_frames(builder: &mut MovieBuilder, track: usize, times: &[i64], keyframes: &[usize]) {
    for (position, time) in times.iter().enumerate() {
        let data = [0xF0, u8::try_from(position).expect("few frames")];
        let packet = NewPacket::new(*time, &data).with_keyframe(keyframes.contains(&position));
        builder.push(track, &packet).expect("the packet is valid");
    }
}

#[test]
fn packets_have_the_same_times_in_the_file() {
    // The sound is in the input, and the frames are in memory. The sound has a delay, and ends before its last packet does.
    let input: Vec<u8> = (0..100).collect();
    let times = [0, 120, 40, 80, 240, 160, 200, 400, 280, 320];
    for layout in layouts() {
        let mut builder = MovieBuilder::new();
        let mut track = NewTrack::new(video(CodecName::H264, Some(AVCC)), 1000);
        track.name = Some("Screen".to_owned());
        track.rotation = 90;
        let frames = builder.add_track(track).expect("the format is valid");
        let mut track = NewTrack::new(audio(CodecName::Aac, Some(&[0x11, 0x90]), 2, 48_000.0), 48_000);
        track.language = Some("fra".to_owned());
        track.is_enabled = false;
        track.alternate_group = 3;
        let sound = builder.add_track(track).expect("the format is valid");
        push_frames(&mut builder, frames, &times, &[0, 7]);
        for number in 0..20u32 {
            let start = number as usize * 5;
            let time = i64::from(number) * 1024 - 1024;
            let packet = NewPacket::new(time, &input[start..start + 4]).with_duration(1024);
            let packet = packet.with_position(start as u64);
            builder.push(sound, &packet).expect("the packet is valid");
        }
        builder.set_end(sound, 18_000).expect("the track exists");

        let mut reader = read(write(builder, &input, layout));
        let [video, audio] = reader.tracks() else {
            panic!("the file has two tracks");
        };
        assert_eq!(
            (
                video.kind,
                video.display.rotation(),
                video.name.as_deref(),
                video.is_enabled
            ),
            (MediaKind::Video, Some(90), Some("Screen"), true)
        );
        assert_eq!(
            (
                audio.language.as_deref(),
                audio.alternate_group,
                audio.is_enabled,
                audio.volume
            ),
            (Some("fra"), 3, false, 256)
        );
        assert_eq!(audio.edits[0].media_time, Some(1024));
        let all = packets(&mut reader);
        let read: Vec<_> = all.iter().filter(|packet| packet.0 == 0).collect();
        let shown: Vec<_> = read.iter().map(|packet| packet.2).collect();
        assert_eq!(shown, times, "{layout:?}");
        assert!(read.iter().all(|packet| packet.1 <= packet.2));
        let keyframes: Vec<_> = read.iter().map(|packet| packet.4).collect();
        assert_eq!(keyframes.iter().filter(|is_keyframe| **is_keyframe).count(), 2);
        assert!(keyframes[0] && keyframes[7]);
        for (number, packet) in all.iter().filter(|packet| packet.0 == 1).enumerate() {
            let time = i64::try_from(number).expect("small number") * 1024 - 1024;
            assert_eq!((packet.2, packet.3), (time, 1024), "{layout:?}");
            assert_eq!(packet.5, input[number * 5..number * 5 + 4]);
        }
    }
}

#[test]
fn a_movie_that_was_made_can_be_cut() {
    let mut builder = MovieBuilder::new();
    let track = builder
        .add_track(NewTrack::new(video(CodecName::H264, Some(AVCC)), 1000))
        .expect("the format is valid");
    let times: Vec<_> = (0..100).map(|number| 500 + number * 40).collect();
    push_frames(&mut builder, track, &times, &[0, 25, 50, 75]);
    let mut movie = builder.finish(io::empty()).expect("the packets are valid");
    // The video starts after half a second.
    assert_eq!(movie.duration_ns(), 4_500_000_000);
    movie
        .cut(1_600_000_000, Some(3_000_000_000), CutStart::KeyFrame)
        .expect("the part has frames");
    let mut reader = read(
        movie
            .write(Vec::new(), Layout::IndexFirst)
            .expect("a vector does not fail"),
    );
    let first = packets(&mut reader).remove(0);
    assert_eq!((first.2, first.5), (0, vec![0xF0, 25]));
}

#[test]
fn formats_are_the_same_after_a_copy() {
    let flac = [&b"fLaC\x80\0\0\x22"[..], &[7; 34]].concat();
    let alac = [3; 24];
    let hevc = [
        &[1][..],
        &[0; 20],
        &[3, 3],
        &[0xA0, 0, 1, 0, 1, 9],
        &[0xA1, 0, 0],
        &[0xA2, 0, 0],
    ]
    .concat();
    let mut in_packets = hevc.clone();
    in_packets[23] = 0x20;
    let opus = b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0";
    let mut hdr = VideoSettings::new(SIZE);
    hdr.pixel_aspect_ratio = Some((4, 3));
    hdr.clean_aperture = CleanAperture::cropped(SIZE, [10, 0, 0, 4]);
    hdr.stereo_layout = Some(StereoLayout::SideBySide);
    hdr.colour = Some(Colour::full_range_bt709());
    hdr.content_light = Some(ContentLight {
        max_content: 1000,
        max_average: 400,
    });
    hdr.mastering_display = Some(MasteringDisplay {
        primaries: [[1, 2], [3, 4], [5, 6]],
        white_point: [7, 8],
        max_luminance: 9,
        min_luminance: 10,
    });
    let pcm = |bits, is_big_endian| CodecName::Pcm(PcmFormat::new_integer(bits, is_big_endian));
    let float = CodecName::Pcm(PcmFormat::new_float(32, false));
    let formats = [
        (*b"avc1", video(CodecName::H264, Some(AVCC))),
        (*b"avc3", video(CodecName::H264, Some(&[1, 66, 0, 30, 0xFF, 0xE0, 0]))),
        (*b"hvc1", TrackFormat::video(CodecName::Hevc, Some(hevc), hdr)),
        (*b"hev1", video(CodecName::Hevc, Some(&in_packets))),
        (*b"FFV1", video(CodecName::Ffv1, Some(&[4, 5]))),
        (*b"FFV1", video(CodecName::Ffv1, None)),
        (*b"vvi1", video(CodecName::Vvc, Some(&[1, 2, 3]))),
        (*b"av01", video(CodecName::Av1, Some(&[0x81, 0, 0, 0]))),
        (*b"mp4v", video(CodecName::Mpeg4Video, Some(&[0, 0, 1, 0xB0]))),
        (*b"mp4v", video(CodecName::Mpeg2Video, None)),
        (*b"mp4v", video(CodecName::MotionJpeg, None)),
        (*b"mp4a", audio(CodecName::Aac, Some(&[0x12, 0x10]), 2, 44_100.0)),
        (*b"mp4a", audio(CodecName::Mp3, None, 2, 22_050.0)),
        (*b"mp4a", audio(CodecName::Vorbis, Some(&[2, 1, 1, 0]), 2, 48_000.0)),
        (*b"fLaC", audio(CodecName::Flac, Some(&flac), 2, 48_000.0)),
        (*b"alac", audio(CodecName::Alac, Some(&alac), 2, 44_100.0)),
        (*b"Opus", audio(CodecName::Opus, Some(opus), 2, 48_000.0)),
        (*b"ipcm", audio(pcm(16, false), None, 6, 48_000.0)),
        (*b"ipcm", audio(pcm(24, true), None, 2, 192_000.0)),
        (*b"fpcm", audio(float, None, 1, 8_000.0)),
        (
            *b"wvtt",
            TrackFormat::text(CodecName::WebVtt, Some(b"WEBVTT\nX:1".to_vec())),
        ),
        (*b"tx3g", TrackFormat::text(CodecName::TimedText, None)),
    ];
    let mut builder = MovieBuilder::new();
    for (_, format) in &formats {
        let track = builder
            .add_track(NewTrack::new(format.clone(), 48_000))
            .expect("the format is valid");
        if format.kind() == MediaKind::Text {
            continue;
        }
        let packet = NewPacket::new(0, &[0; 24]).with_duration(1000);
        builder.push(track, &packet).expect("the packet is valid");
    }
    let reader = read(write(builder, &[], Layout::IndexFirst));
    assert_eq!(reader.tracks().len(), formats.len());
    for (track, (kind, format)) in reader.tracks().iter().zip(&formats) {
        let entry = &track.entries[0];
        assert_eq!((entry.format(), entry.codec()), (*kind, format.codec));
        match format.codec {
            CodecName::TimedText => {}
            _ => assert_eq!(entry.decoder_config(), format.config, "{}", format.codec),
        }
        if let Some(settings) = entry.audio() {
            let expected = match &format.settings {
                xmf_mp4::file::MediaSettings::Audio(expected) => expected,
                _ => panic!("this is a sound"),
            };
            assert_eq!(
                (settings.channels, settings.sample_rate),
                (expected.channels, expected.sample_rate)
            );
        }
    }
    let entry = &reader.tracks()[2].entries[0];
    assert_eq!(entry.dimensions(), Some(SIZE));
    assert_eq!(entry.pixel_aspect_ratio(), hdr.pixel_aspect_ratio);
    assert_eq!(entry.clean_aperture(), hdr.clean_aperture);
    assert_eq!(entry.stereo_layout(), hdr.stereo_layout);
    assert_eq!(entry.colour(), hdr.colour);
    assert_eq!(entry.mastering_display(), hdr.mastering_display);
    assert_eq!(entry.content_light(), hdr.content_light);
    // The display is wider than the pictures: 320 × 4/3.
    assert_eq!(reader.tracks()[2].display.width >> 16, 427);
}

#[test]
fn packets_describe_some_codecs() {
    /// The start of a key frame of VP8, without its picture.
    fn vp8_frame(size: Dimensions) -> Vec<u8> {
        let size = [size.width, size.height].map(|size| u16::try_from(size).expect("small size").to_le_bytes());
        [&[0x10, 0, 0, 0x9D, 0x01, 0x2A][..], &size.concat(), &[0; 8]].concat()
    }

    let input = vp8_frame(SIZE);
    let mut builder = MovieBuilder::new();
    let track = builder
        .add_track(NewTrack::new(video(CodecName::Vp8, None), 1000))
        .expect("the format is valid");
    builder
        .push(track, &NewPacket::new(0, &input).with_position(0))
        .expect("the frame is valid");
    builder
        .push(track, &NewPacket::new(40, &[1, 0, 0]).with_keyframe(false))
        .expect("the frame is valid");
    // The size changes, then it is the same as before.
    for time in [80, 120] {
        let frame = vp8_frame(Dimensions::new(640, 480));
        let packet = NewPacket::new(time, &frame);
        builder.push(track, &packet).expect("the frame is valid");
    }
    let error = builder.push(track, &NewPacket::new(160, &[1, 2, 3]));
    let Err(BuildError::Format(error)) = error else {
        panic!("this is not a key frame: {error:?}");
    };
    assert_eq!(error, FormatError::InvalidPacket(CodecName::Vp8));
    assert_eq!(error.to_string(), "the first packet of a track is not valid: vp8");

    let mut reader = read(write(builder, &input, Layout::IndexFirst));
    let sizes: Vec<_> = reader.tracks()[0]
        .entries
        .iter()
        .map(|entry| entry.dimensions().expect("this is a video"))
        .collect();
    assert_eq!(sizes, [SIZE, Dimensions::new(640, 480)]);
    let mut entries = Vec::new();
    while let Some(packet) = reader.next_packet().expect("the file is valid") {
        entries.push((packet.presentation_time, packet.entry));
    }
    assert_eq!(entries, [(0, 0), (40, 0), (80, 1), (120, 1)]);
}

#[test]
fn texts_come_back_from_the_file() {
    let cue = |start, end, text: &str| {
        let mut cue = Cue::default();
        (cue.start, cue.end, cue.text) = (start, end, text.to_owned());
        cue
    };
    let cues = [
        cue(1000, 3000, "<i>One</i>"),
        cue(2000, 2500, "Two"),
        cue(5000, 6000, "Three"),
    ];
    for codec in [CodecName::WebVtt, CodecName::TimedText] {
        for layout in layouts() {
            let mut builder = MovieBuilder::new();
            let track = builder
                .add_track(NewTrack::new(TrackFormat::text(codec, None), 1000))
                .expect("the format is valid");
            for cue in cues.iter().rev() {
                builder.push_cue(track, cue.clone()).expect("the text is valid");
            }
            let mut reader = read(write(builder, &[], layout));
            let mut decoder = CueDecoder::new(codec).expect("this is a text");
            let mut found = Vec::new();
            while let Some(packet) = reader.next_packet().expect("the file is valid") {
                let start = packet.presentation_time;
                found.extend(decoder.push(start, start + i64::from(packet.duration), packet.data));
            }
            found.extend(decoder.finish());
            found.sort_by_key(|cue| cue.start);
            if codec == CodecName::WebVtt {
                assert_eq!(found, cues, "{layout:?}");
            } else {
                // This format has one text at a time.
                let texts: Vec<_> = found.iter().map(|cue| (cue.start, cue.end, &cue.text[..])).collect();
                assert_eq!(
                    texts,
                    [
                        (1000, 2000, "<i>One</i>"),
                        (2000, 2500, "<i>One</i>\nTwo"),
                        (2500, 3000, "<i>One</i>"),
                        (5000, 6000, "Three")
                    ]
                );
            }
        }
    }
    assert!(CueDecoder::new(CodecName::Aac).is_none());
}

#[test]
fn what_is_not_valid_is_refused() {
    let invalid = |format: TrackFormat| match MovieBuilder::new().add_track(NewTrack::new(format, 1000)) {
        Err(BuildError::Format(error)) => error,
        other => panic!("the format is not valid: {other:?}"),
    };
    let settings = FormatError::InvalidSettings;
    assert_eq!(invalid(video(CodecName::H264, None)), settings(CodecName::H264));
    assert_eq!(
        invalid(video(CodecName::Hevc, Some(&[1, 2]))),
        settings(CodecName::Hevc)
    );
    assert_eq!(invalid(video(CodecName::Av1, Some(&[1]))), settings(CodecName::Av1));
    for (channels, rate) in [(0, 48_000.0), (70_000, 48_000.0), (2, 0.0), (2, f64::NAN), (2, 1e12)] {
        let format = audio(CodecName::Mp3, None, channels, rate);
        assert_eq!(invalid(format), settings(CodecName::Mp3));
    }
    assert_eq!(
        invalid(audio(CodecName::Opus, Some(b"Opus"), 2, 48_000.0)),
        settings(CodecName::Opus)
    );
    assert_eq!(
        invalid(video(CodecName::ProRes, None)),
        FormatError::Unsupported(CodecName::ProRes)
    );
    let mut large = video(CodecName::H264, Some(AVCC));
    large.settings = xmf_mp4::file::MediaSettings::Video(VideoSettings::new(Dimensions::new(70_000, 10)));
    assert_eq!(invalid(large), settings(CodecName::H264));

    let mut builder = MovieBuilder::new();
    let format = video(CodecName::H264, Some(AVCC));
    assert!(builder.add_track(NewTrack::new(format.clone(), 0)).is_err());
    let track = builder
        .add_track(NewTrack::new(format, 1000))
        .expect("the format is valid");
    for packet in [NewPacket::new(0, &[]), NewPacket::new(i64::MIN, &[1])] {
        assert!(builder.push(track, &packet).is_err(), "{packet:?}");
    }
    assert!(builder.push(track + 1, &NewPacket::new(0, &[1])).is_err());
    assert!(builder.push_cue(track, Cue::default()).is_err());
    assert!(builder.set_end(track + 1, 0).is_err());
    for position in [8, u64::MAX] {
        let mut builder = MovieBuilder::new();
        let track = NewTrack::new(video(CodecName::H264, Some(AVCC)), 1000);
        let track = builder.add_track(track).expect("the format is valid");
        let packet = NewPacket::new(0, &[1, 2, 3]).with_position(position);
        builder.push(track, &packet).expect("the input is not known yet");
        let error = builder
            .finish(Cursor::new([0; 10]))
            .expect_err("the packet is not there");
        assert_eq!(
            error.to_string(),
            "cannot make an MP4 file: a packet is not in the input"
        );
    }
    push_frames(&mut builder, track, &[0, i64::MAX / 16], &[0]);
    let error = builder.finish(io::empty()).expect_err("the times are too far");
    assert_eq!(
        error.to_string(),
        "cannot make an MP4 file: two packets are too far from each other"
    );
}

#[test]
fn a_movie_without_packets_cannot_be_written() {
    let mut builder = MovieBuilder::new();
    builder
        .add_track(NewTrack::new(video(CodecName::H264, Some(AVCC)), 1000))
        .expect("the format is valid");
    let mut movie = builder.finish(io::empty()).expect("nothing is wrong yet");
    assert_eq!(movie.tracks().len(), 0);
    assert!(movie.write(Vec::new(), Layout::IndexFirst).is_err());
    assert!(Reader::new(Cursor::new(Vec::new())).is_err());
}
