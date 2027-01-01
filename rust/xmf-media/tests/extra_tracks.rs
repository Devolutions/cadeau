//! Follows the sound, the events and the tags of recordings through copies, in WebM and MP4.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::cast_sign_loss)]

#[allow(dead_code)] // The other tests use the rest.
mod recordings;

use core::ops::ControlFlow;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use recordings::{codecs, containers, encode, webm_header, TempFile, HEIGHT, PICTURES, STEP_NS, WIDTH};
use xmf_media::{
    rewrite_file, Container, Converter, ConverterSettings, EncodeError, Group, Losses, PictureEncoder, PictureFormat,
    RedactArea, RedactError, Redactor, Rewrite, RewriteError, VideoCodec, VideoFile,
};
use xmf_webm::{
    CodecId, Frame, Muxer, Packet, Reader, SimpleTag, Tag, TagTarget, TextCue, TextKind, Track, TrackSettings,
};

/// `OpusHead` for two channels, with 312 samples to drop at the start.
const HEAD: &[u8; 19] = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
const PACKET_NS: u64 = 20_000_000;
const PADDING_NS: u64 = 5_000_000;
const END_NS: u64 = PICTURES as u64 * STEP_NS;

/// What a file has besides its video.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Extras {
    /// Time, data, and what to drop at the end.
    sound: Vec<(u64, Vec<u8>, u64)>,
    events: Vec<(u64, String, String)>,
    tags: Vec<(String, String)>,
}

impl Extras {
    /// Makes sound from a time to the end.
    fn new(sound_ns: u64) -> Self {
        let times = (sound_ns..END_NS).step_by(PACKET_NS as usize);
        let last = (END_NS - sound_ns).div_ceil(PACKET_NS) - 1;
        Self {
            sound: (0u64..)
                .zip(times)
                .map(|(index, time_ns)| {
                    let padding_ns = if index == last { PADDING_NS } else { 0 };
                    (time_ns, vec![0xFC, index as u8, 1, 2, 3], padding_ns)
                })
                .collect(),
            events: vec![
                (0, "window".into(), "Notepad".into()),
                (330_000_000, "command".into(), "dir\n\nsecond part\n".into()),
                (330_000_000, "window".into(), String::new()),
                (END_NS - 1_000_000, "end".into(), "é".into()),
            ],
            tags: vec![("TITLE".into(), "A title".into()), ("USER".into(), "somebody".into())],
        }
    }

    /// Same times as those of WebM, which are in milliseconds.
    fn is_same_as(&self, other: &Self) -> bool {
        let is_near = |a: u64, b: u64| a.abs_diff(b) <= 1_000_000;
        let sound = self.sound.iter().zip(&other.sound);
        let events = self.events.iter().zip(&other.events);
        self.sound.len() == other.sound.len()
            && sound
                .into_iter()
                .all(|(a, b)| is_near(a.0, b.0) && a.1 == b.1 && is_near(a.2, b.2))
            && self.events.len() == other.events.len()
            && events
                .into_iter()
                .all(|(a, b)| is_near(a.0, b.0) && (&a.1, &a.2) == (&b.1, &b.2))
            && self.tags == other.tags
    }

    fn webm(&self, codec: VideoCodec) -> Vec<u8> {
        self.webm_from(codec, 0)
    }

    /// Makes a file whose first picture is at a time, and the others too much later.
    fn webm_from(&self, codec: VideoCodec, first_ns: u64) -> Vec<u8> {
        let packets = encode(codec);
        let (mut header, video) = webm_header(codec, &packets[0].data);
        let mut sound = Track::audio(CodecId::Opus, 48_000.0, 2);
        sound.codec_private = Some(HEAD.to_vec());
        sound.codec_delay_ns = 6_500_000;
        let sound = header.add_track(sound).unwrap();
        let events = header.add_track(Track::text(TextKind::Metadata)).unwrap();
        header.tags = self.tags.iter().map(|(name, value)| Tag::new(name, value)).collect();

        let mut frames = Vec::new();
        for packet in packets {
            frames.push((first_ns + packet.time_ns, video, packet.is_key_frame, packet.data, None));
        }
        for (time_ns, data, padding_ns) in &self.sound {
            let padding_ns = Some(*padding_ns as i64).filter(|padding_ns| *padding_ns > 0);
            frames.push((*time_ns, sound, true, data.clone(), padding_ns));
        }
        for (time_ns, kind, text) in &self.events {
            let data = format!("{kind}\n\n{text}").into_bytes();
            frames.push((*time_ns, events, true, data, None));
        }
        frames.sort_by_key(|frame| frame.0);
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        for (timestamp_ns, track, is_keyframe, data, discard_padding_ns) in &frames {
            let mut packet = Packet::new(Frame {
                track: *track,
                timestamp_ns: *timestamp_ns,
                is_keyframe: *is_keyframe,
                discard_padding_ns: *discard_padding_ns,
                data,
            });
            packet.duration_ns = (*track == events).then_some(1_000_000_000);
            muxer.write_packet(packet).unwrap();
        }
        muxer.finalize().unwrap().into_inner()
    }

    fn mp4(&self) -> Vec<u8> {
        let mut header = xmf_mp4::MovieHeader::new(xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264));
        header.audio = Some(xmf_mp4::AudioTrack::opus(*HEAD));
        header.events = true;
        header.tags.clone_from(&self.tags);
        let mut muxer = xmf_mp4::Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        let mut sound = self.sound.iter().peekable();
        let mut events = self.events.iter().peekable();
        for packet in encode(VideoCodec::H264) {
            let end_ns = packet.time_ns + STEP_NS;
            let frame = xmf_mp4::Frame::video(packet.time_ns, packet.is_key_frame, &packet.data);
            muxer.write_frame(frame).unwrap();
            while let Some((time_ns, data, padding_ns)) = sound.next_if(|packet| packet.0 < end_ns) {
                let mut frame = xmf_mp4::Frame::audio(*time_ns, data);
                frame.discard_padding_ns = *padding_ns;
                muxer.write_frame(frame).unwrap();
            }
            while let Some((time_ns, kind, text)) = events.next_if(|event| event.0 < end_ns) {
                muxer.write_event(*time_ns, kind, text).unwrap();
            }
        }
        muxer.finalize_at(END_NS).unwrap().into_inner()
    }

    fn read(path: &Path) -> Self {
        let file = fs::File::open(path).unwrap();
        let mut extras = Self::default();
        if let Ok(recording) = xmf_mp4::Recording::parse(&file) {
            assert_eq!(recording.audio().unwrap().codec_private, HEAD);
            extras.tags = recording.tags().to_vec();
            extras.tags.sort();
            let mut frames = recording.into_frames();
            while let Some(frame) = frames.next_frame().unwrap() {
                match frame.event() {
                    Some((kind, text)) => extras.events.push((frame.timestamp_ns, kind.into(), text.into())),
                    None if frame.track == xmf_mp4::Track::Audio => {
                        let packet = (frame.timestamp_ns, frame.data.to_vec(), frame.discard_padding_ns);
                        extras.sound.push(packet);
                    }
                    None => {}
                }
            }
            return extras;
        }
        let mut reader = Reader::new(file).unwrap();
        let sound = &reader.header().tracks[1];
        assert_eq!(sound.codec_private.as_deref(), Some(&HEAD[..]));
        assert_eq!(sound.codec_delay_ns, 6_500_000);
        let TrackSettings::Audio(settings) = &sound.settings else {
            unreachable!()
        };
        assert_eq!(settings.channels, 2);
        assert_eq!(reader.header().tracks[2].codec_id, CodecId::WebVtt(TextKind::Metadata));
        let [_, sound, events] = [0, 1, 2].map(|index| reader.header().track_number(index).unwrap());
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
        let tags = reader.header().tags.iter().flat_map(|tag| &tag.simple_tags);
        extras.tags = tags.map(|tag| (text(&tag.name), text(&tag.value))).collect();
        // The title comes last in MP4.
        extras.tags.sort();
        while let Some(packet) = reader.next_frame().unwrap() {
            let frame = packet.frame;
            if frame.track == sound {
                let padding_ns = frame.discard_padding_ns.unwrap_or(0) as u64;
                extras.sound.push((frame.timestamp_ns, frame.data.to_vec(), padding_ns));
            } else if frame.track == events {
                let cue = TextCue::parse(frame.data).unwrap();
                assert_eq!(packet.duration_ns, Some(1_000_000_000));
                extras
                    .events
                    .push((frame.timestamp_ns, cue.identifier.into(), cue.text.into()));
            }
        }
        extras
    }
}

fn convert(input: &Path, output: &Path, codec: VideoCodec) -> (Losses, u64) {
    convert_to(input, output, codec, Container::for_output(None, codec))
}

fn convert_to(input: &Path, output: &Path, codec: VideoCodec, container: Container) -> (Losses, u64) {
    let mut settings = ConverterSettings::new(codec);
    settings.container = Some(container);
    let mut converter = Converter::open(input).unwrap();
    converter.run(output, settings, |_| ControlFlow::Continue(())).unwrap();
    (converter.losses(codec, container), converter.lost_pictures())
}

fn picture_times(path: &Path) -> Vec<u64> {
    let mut file = VideoFile::open(path).unwrap();
    let mut times = Vec::new();
    while let Some(packet) = file.next_packet().unwrap() {
        times.push(packet.time_ns);
    }
    times
}

#[test]
fn conversions_keep_sound_events_and_tags() {
    let extras = Extras::new(0);
    for from in codecs() {
        let file = match from {
            VideoCodec::H264 => extras.mp4(),
            _ => extras.webm(from),
        };
        let input = TempFile::with(&format!("extras-{from}"), &file);
        assert!(Extras::read(&input.0).is_same_as(&extras));
        for to in codecs() {
            let output = TempFile::new(&format!("extras-{from}-{to}"));
            for container in containers(to) {
                assert_eq!(convert_to(&input.0, &output.0, to, container), (Losses::default(), 0));
                let copied = Extras::read(&output.0);
                assert!(
                    copied.is_same_as(&extras),
                    "{from} to {to} in {container:?}: {copied:?}"
                );
                assert_eq!(picture_times(&output.0).len(), usize::from(PICTURES));
            }
        }
    }
}

/// The events and the tags of an MP4 file are hidden as those of a WebM file.
#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn hidden_areas_and_texts_are_the_same_in_mp4() {
    let extras = Extras::new(0);
    for (codec, file) in [
        (VideoCodec::Vp8, extras.webm(VideoCodec::Vp8)),
        (VideoCodec::H264, extras.mp4()),
    ] {
        let input = TempFile::with(&format!("extras-redact-{codec}"), &file);
        let output = TempFile::new(&format!("extras-redact-{codec}-out"));
        let run = |redactor: &Redactor| {
            let summary = redactor.run(&output.0, |_| ControlFlow::Continue(())).unwrap();
            let file = fs::read(&output.0).unwrap();
            let has = |text: &str| file.windows(text.len()).any(|bytes| bytes == text.as_bytes());
            // Nothing else in the file has a text that was removed.
            let found = ["Notepad", "second part", "é", "A title", "somebody"].map(has);
            (summary, Extras::read(&output.0), found)
        };
        let mut redactor = Redactor::open(&input.0).unwrap();
        let area = RedactArea {
            x: 0,
            y: 0,
            width: WIDTH,
            height: HEIGHT,
            start_ns: 5 * STEP_NS,
            end_ns: 6 * STEP_NS,
            ..RedactArea::default()
        };
        redactor.add_area(&area).unwrap();

        // An event has a duration of one second, so the first three are still there during the area.
        let (summary, copied, found) = run(&redactor);
        assert!(summary.encoded_pictures > 0);
        assert_eq!(summary.remaining_texts, 3, "{codec}");
        assert!(copied.is_same_as(&extras), "{codec}: {copied:?}");
        assert_eq!(found, [true; 5]);

        redactor.remove_texts(3 * STEP_NS..4 * STEP_NS).unwrap();
        let (summary, copied, found) = run(&redactor);
        assert_eq!(summary.remaining_texts, 0, "{codec}");
        let mut expected = extras.clone();
        expected.events.drain(..3);
        assert!(copied.is_same_as(&expected), "{codec}: {copied:?}");
        assert_eq!(found, [false, false, true, true, true], "{codec}");

        redactor.remove_tags();
        let (_, copied, found) = run(&redactor);
        expected.tags.clear();
        assert!(copied.is_same_as(&expected), "{codec}: {copied:?}");
        assert_eq!(found, [false, false, true, false, false], "{codec}");

        // Without an area, the pictures are copied.
        let mut redactor = Redactor::open(&input.0).unwrap();
        redactor.remove_texts(0..END_NS).unwrap();
        let (summary, copied, found) = run(&redactor);
        assert_eq!((summary.encoded_pictures, summary.remaining_texts), (0, 0));
        assert!(copied.events.is_empty() && copied.sound.len() == extras.sound.len());
        assert_eq!(found, [false, false, false, true, true], "{codec}");
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn late_sound_starts_with_silence_in_mp4() {
    let extras = Extras::new(705_000_000);
    let input = TempFile::with("extras-late", &extras.webm(VideoCodec::Vp8));
    let output = TempFile::new("extras-late-out");
    convert(&input.0, &output.0, VideoCodec::H264);
    let mut copied = Extras::read(&output.0);
    let sound = copied.sound.split_off(35);
    assert!(copied.sound.iter().all(|(_, data, _)| data == &[0xFC, 0xFF, 0xFE]));
    assert!(copied.sound[0].0 <= 6_000_000);
    copied.sound = sound;
    assert!(copied.is_same_as(&extras), "{copied:?}");
}

/// An MP4 file starts with its first picture. So this one starts with the sound, and lasts longer.
#[test]
fn nothing_is_lost_before_the_first_picture_in_mp4() {
    // The second time is longer than packets usually wait.
    for first_ns in [480_000_000, 2_600_000_000] {
        let mut extras = Extras::new(0);
        extras.events.insert(1, (20_000_000, "window".into(), "Paint".into()));
        let input = TempFile::with("extras-early", &extras.webm_from(VideoCodec::Vp8, first_ns));
        let mut times = picture_times(&input.0);
        assert_eq!(times[0], first_ns);
        for codec in codecs() {
            let output = TempFile::new(&format!("extras-early-{codec}"));
            assert_eq!(
                convert_to(&input.0, &output.0, codec, Container::Mp4),
                (Losses::default(), 0)
            );
            let copied = Extras::read(&output.0);
            assert!(copied.is_same_as(&extras), "{codec}, {first_ns}: {copied:?}");
            times[0] = 0;
            assert_eq!(picture_times(&output.0), times, "{codec}, {first_ns}");
        }

        // With only an event before the first picture, the sound has silence before it.
        let mut extras = Extras::new(first_ns + 100_000_000);
        extras.events.truncate(2);
        let input = TempFile::with("extras-early-event", &extras.webm_from(VideoCodec::Vp8, first_ns));
        for codec in codecs() {
            let output = TempFile::new(&format!("extras-early-event-{codec}"));
            convert_to(&input.0, &output.0, codec, Container::Mp4);
            let mut copied = Extras::read(&output.0);
            let silent = copied.sound.len() - extras.sound.len();
            copied.sound.drain(..silent);
            assert!(copied.is_same_as(&extras), "{codec}, {first_ns}: {copied:?}");
        }
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn a_damaged_packet_of_sound_costs_no_picture() {
    let mut extras = Extras::new(0);
    let good = extras.sound[60].1.clone();
    extras.sound[60].1 = vec![0xFC, 60, 9, 8, 7];
    let mut file = extras.mp4();
    let at = file.windows(5).position(|bytes| bytes == [0xFC, 60, 9, 8, 7]).unwrap();
    // No packet can have so many frames.
    file[at..at + 2].copy_from_slice(&[0xFF, 0xFF]);
    let input = TempFile::with("extras-damaged", &file);
    for codec in codecs() {
        let output = TempFile::new(&format!("extras-damaged-{codec}"));
        assert_eq!(convert(&input.0, &output.0, codec).1, 0);
        assert_eq!(picture_times(&output.0).len(), usize::from(PICTURES));
        let copied = Extras::read(&output.0);
        assert_eq!(copied.sound.len(), extras.sound.len() - 1);
        assert!(copied.sound.iter().all(|(_, data, _)| data != &good));
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn what_mp4_cannot_have_is_told() {
    let extras = Extras::new(0);
    let check = |name: &str, change: &dyn Fn(&mut xmf_webm::SegmentHeader), expected: &dyn Fn(&mut Losses)| {
        let packets = encode(VideoCodec::Vp8);
        let (mut header, video) = webm_header(VideoCodec::Vp8, &packets[0].data);
        header.tags = extras.tags.iter().map(|(name, value)| Tag::new(name, value)).collect();
        change(&mut header);
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        for packet in &packets {
            muxer.write_frame(recordings::frame(video, packet)).unwrap();
        }
        let input = TempFile::with(name, &muxer.finalize().unwrap().into_inner());
        let mut losses = Losses::default();
        expected(&mut losses);
        let output = TempFile::new(&format!("{name}-out"));
        assert_eq!(convert(&input.0, &output.0, VideoCodec::H264).0, losses, "{name}");
        assert_eq!(
            Converter::open(&input.0)
                .unwrap()
                .losses(VideoCodec::Av1, Container::WebM),
            Losses::default()
        );
    };
    let opus = || {
        let mut track = Track::audio(CodecId::Opus, 48_000.0, 2);
        track.codec_private = Some(HEAD.to_vec());
        track
    };
    check("extras-nothing", &|_| {}, &|_| {});
    check(
        "extras-sound",
        &|header| assert!(header.add_track(opus()).is_ok()),
        &|_| {},
    );
    check(
        "extras-two-sounds",
        &|header| {
            header.add_track(opus()).unwrap();
            header.add_track(opus()).unwrap();
        },
        &|losses| losses.sound = true,
    );
    check(
        "extras-subtitles",
        &|header| assert!(header.add_track(Track::text(TextKind::Subtitles)).is_ok()),
        &|losses| losses.text = true,
    );
    check(
        "extras-statistics",
        &|header| header.tags.push(Tag::new("NUMBER_OF_BYTES", "12")),
        &|_| {},
    );
    check(
        "extras-same-name",
        &|header| header.tags.push(Tag::new("USER", "somebody else")),
        &|losses| losses.tags = true,
    );
    check(
        "extras-tag-of-track",
        &|header| {
            let mut tag = Tag::new("PLACE", "left");
            tag.targets = vec![TagTarget::Track(header.track_number(0).unwrap())];
            header.tags.push(tag);
        },
        &|losses| losses.tags = true,
    );
    check(
        "extras-binary-tag",
        &|header| {
            let tag = SimpleTag {
                name: b"DATA".to_vec(),
                binary: Some(vec![1, 2, 3]),
                ..SimpleTag::default()
            };
            header.tags[0].simple_tags.push(tag);
        },
        &|losses| losses.tags = true,
    );
}

/// Replaces some bytes. A finished file still has the header from before the recording, which no longer counts.
fn replace_all(file: &mut [u8], from: &[u8], to: &[u8]) {
    let places = (0..=file.len() - from.len()).filter(|start| file[*start..].starts_with(from));
    let places: Vec<_> = places.collect();
    assert!(!places.is_empty());
    for start in places {
        file[start..start + from.len()].copy_from_slice(to);
    }
}

/// Says that a track has the chapters of the first one.
fn add_chapters(file: &mut Vec<u8>, track: u32) {
    let mut reference = Vec::new();
    for part in [
        &20u32.to_be_bytes()[..],
        b"tref",
        &12u32.to_be_bytes(),
        b"chap",
        &track.to_be_bytes(),
    ] {
        reference.extend_from_slice(part);
    }
    let movie = file.windows(4).rposition(|bytes| bytes == b"moov").unwrap() - 4;
    let video = movie + file[movie..].windows(4).position(|bytes| bytes == b"trak").unwrap() - 4;
    let size_at = |file: &[u8], start: usize| u32::from_be_bytes(file[start..start + 4].try_into().unwrap());
    let end = video + size_at(file, video) as usize;
    for start in [movie, video] {
        let size = size_at(file, start) + reference.len() as u32;
        file[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }
    file.splice(end..end, reference);
}

/// Copies a file as it is.
struct Plain;

impl Rewrite for Plain {
    fn needs_encoding(&mut self, _: &Group) -> bool {
        false
    }

    fn create_encoder(&mut self, _: &Group, _: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        Err(EncodeError::Failed)
    }
}

/// Files of other programs have tracks that our copies cannot have.
#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn lost_tracks_of_other_mp4_files_are_told() {
    let file = Extras::new(0).mp4();
    let check = |name: &str, change: &dyn Fn(&mut Vec<u8>), expected: &dyn Fn(&mut Losses)| {
        let mut losses = Losses::default();
        expected(&mut losses);
        let mut changed = file.clone();
        change(&mut changed);
        let input = TempFile::with(name, &changed);
        let converter = Converter::open(&input.0).unwrap();
        for container in [Container::WebM, Container::Mp4] {
            assert_eq!(converter.losses(VideoCodec::Vp9, container), losses, "{name}");
        }
        let output = TempFile::new(&format!("{name}-out"));
        let copied = rewrite_file(&input.0, &output.0, &mut Plain);
        let opened = Redactor::open(&input.0);
        if losses == Losses::default() {
            assert!(copied.is_ok() && opened.is_ok(), "{name}");
        } else {
            assert!(
                matches!(copied, Err(RewriteError::Unsupported(_))),
                "{name}: {copied:?}"
            );
            assert!(!output.0.exists());
            let mut redactor = opened.unwrap();
            redactor.remove_tags();
            let run = |redactor: &Redactor| redactor.run(&output.0, |_| ControlFlow::Continue(()));
            assert!(matches!(run(&redactor), Err(RedactError::LostTracks)), "{name}");
            assert!(!output.0.exists());
            redactor.drop_tracks();
            run(&redactor).unwrap();
            assert_eq!(picture_times(&output.0).len(), usize::from(PICTURES), "{name}");
        }
    };
    check("foreign-none", &|_| {}, &|_| {});
    // The name of another codec.
    let sound = |file: &mut Vec<u8>| replace_all(file, b"Opus", b"mp4a");
    check("foreign-sound", &sound, &|losses| losses.sound = true);
    // The same format without our name.
    let text = |file: &mut Vec<u8>| replace_all(file, b"Events\0", b"Titles\0");
    check("foreign-text", &text, &|losses| losses.text = true);
    let chapters = |file: &mut Vec<u8>| {
        text(file);
        add_chapters(file, 3);
    };
    check("foreign-chapters", &chapters, &|losses| losses.chapters = true);
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn the_title_of_webm_becomes_a_tag_in_mp4() {
    for (tags, expected) in [(vec![], "Title"), (vec![Tag::new("TITLE", "Other")], "Other")] {
        let packets = encode(VideoCodec::Vp8);
        let (mut header, video) = webm_header(VideoCodec::Vp8, &packets[0].data);
        header.title = Some(b"Title".to_vec());
        header.tags = tags;
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        for packet in &packets {
            muxer.write_frame(recordings::frame(video, packet)).unwrap();
        }
        let input = TempFile::with("extras-title", &muxer.finalize().unwrap().into_inner());
        let output = TempFile::new("extras-title-out");
        convert(&input.0, &output.0, VideoCodec::H264);
        let recording = xmf_mp4::Recording::parse(fs::File::open(&output.0).unwrap()).unwrap();
        assert_eq!(recording.tags(), [("TITLE".to_owned(), expected.to_owned())]);
    }
}

/// The text of an event that has no kind is not taken for a packet of sound.
#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn a_damaged_event_is_no_sound() {
    let mut file = Extras::new(0).mp4();
    let at = file
        .windows(14)
        .position(|bytes| {
            bytes
                == b"window
Notepad"
        })
        .unwrap();
    file[at + 6] = b' ';
    let input = TempFile::with("extras-bad-event", &file);
    let output = TempFile::new("extras-bad-event-out");
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.remove_texts(0..u64::MAX).unwrap();
    let summary = redactor.run(&output.0, |_| ControlFlow::Continue(())).unwrap();
    let copy = fs::read(&output.0).unwrap();
    assert!(!copy.windows(7).any(|bytes| bytes == b"Notepad"), "{summary:?}");
}

/// Nothing of the sound of a time stays in MP4 either, and the rest keeps its times.
#[test]
#[cfg_attr(not(all(feature = "h264", feature = "opus")), ignore = "needs H.264 and Opus")]
fn sound_becomes_silent_in_both_containers() {
    const SILENT: [u8; 3] = [0xFC, 0xFF, 0xFE];
    for start_ns in [0, 705_000_000] {
        let extras = Extras::new(start_ns);
        // The second file has a hole in its sound.
        let mut with_hole = extras.clone();
        with_hole.sound.drain(20..30);
        for extras in [extras, with_hole] {
            for (name, file) in [("webm", extras.webm(VideoCodec::Vp8)), ("mp4", extras.mp4())] {
                let input = TempFile::with(&format!("extras-silence-{name}"), &file);
                let output = TempFile::new(&format!("extras-silence-out-{name}"));
                // The writer of MP4 files can fill the holes with silence.
                let before = Extras::read(&input.0);
                for time in [
                    0..400_000_000,
                    720_000_000..1_000_000_000,
                    1_100_000_000..1_110_000_000,
                    0..u64::MAX,
                ] {
                    let mut redactor = Redactor::open(&input.0).unwrap();
                    redactor.silence_sound(time.clone()).unwrap();
                    redactor.run(&output.0, |_| ControlFlow::Continue(())).unwrap();
                    let copied = Extras::read(&output.0);
                    let case = format!("{name}, sound from {start_ns}, silent for {time:?}");
                    assert_eq!((&copied.events, &copied.tags), (&before.events, &before.tags));
                    // Silence can be there before a sound that starts late, but nothing moves.
                    let added = copied.sound.len() - before.sound.len();
                    let (added, sound) = copied.sound.split_at(added);
                    assert!(added.iter().all(|(_, data, _)| data == &SILENT), "{case}");
                    for (old, new) in before.sound.iter().zip(sound) {
                        assert!(
                            old.0.abs_diff(new.0) <= 1_000_000 && old.2 == new.2,
                            "{case}: {old:?}, {new:?}"
                        );
                        // What is heard, with one more packet on each side.
                        let heard_ns = old.0.saturating_sub(6_500_000);
                        let is_silent =
                            heard_ns < time.end.saturating_add(PACKET_NS) && heard_ns + 2 * PACKET_NS > time.start;
                        let expected = if is_silent { &SILENT[..] } else { &old.1 };
                        assert_eq!(new.1, expected, "{case}: {old:?}");
                    }
                }
            }
        }
    }
}
