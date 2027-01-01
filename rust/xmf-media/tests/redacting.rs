//! Tests of the copies where something is hidden.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

mod event_lists;
mod recordings;

use std::fs;
use std::io::Cursor;
use std::ops::ControlFlow;
use std::path::Path;

use event_lists::List;
use recordings::{
    codecs, encode, encode_with, frame, level, recording, recording_of, webm_header, Packet, TempFile, HEIGHT,
    KEY_FRAMES, PICTURES, STEP_NS, WIDTH,
};
use xmf_bitstream as _;
use xmf_media::{
    AudioCodec, AudioDecoder, EncodeError, Error, RedactArea, RedactError, RedactStyle, RedactSummary, Redactor,
    RewriteError, VideoCodec, VideoDecoder, VideoFile,
};
use xmf_opus::{Application, Bitrate, Channels, SampleRate, StreamHeader};
use xmf_webm::{
    check_event_list, BlockAddition, Chapter, ChapterTitle, CodecId, EventListCheck, Frame, Muxer, Reader, Tag,
    TagTarget, TextCue, TextKind, Track, TrackSettings,
};
use {xmf_color as _, xmf_vorbis as _};

const MS: u64 = 1_000_000;
/// The area of the tests, from an odd position to another one.
const LEFT: u32 = 33;
const TOP: u32 = 17;
const SIDE: u32 = 50;

fn time(index: u8) -> u64 {
    u64::from(index) * STEP_NS
}

fn area(start_ns: u64, end_ns: u64) -> RedactArea {
    RedactArea {
        x: LEFT,
        y: TOP,
        width: SIDE,
        height: SIDE,
        start_ns,
        end_ns,
        picture_size: None,
        style: RedactStyle::Black,
    }
}

fn run(redactor: &Redactor, input: &Path) -> (TempFile, Result<RedactSummary, RedactError>) {
    let name = input.file_name().unwrap().to_str().unwrap();
    let output = TempFile(input.with_file_name(format!("{name}-copy")));
    let result = redactor.run(&output.0, |_| ControlFlow::Continue(()));
    assert!(!input.with_file_name(format!("{name}-copy.part")).exists());
    assert_eq!(output.0.exists(), result.is_ok());
    (output, result)
}

/// Hides areas, and returns the copy with the number of pictures that were encoded.
fn hide(input: &TempFile, areas: &[RedactArea]) -> (TempFile, u64) {
    let mut redactor = Redactor::open(&input.0).unwrap();
    areas.iter().for_each(|area| redactor.add_area(area).unwrap());
    let (output, result) = run(&redactor, &input.0);
    let summary = result.unwrap();
    assert_eq!(summary.lost_pictures, 0);
    (output, summary.encoded_pictures)
}

/// Decodes all the pictures. Returns their times, and the levels in the middle of the area, next to it, and in a corner.
fn levels(path: &Path) -> Vec<(u64, [u8; 3])> {
    let mut file = VideoFile::open(path).unwrap();
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    let mut levels = Vec::new();
    let mut take = |decoder: &mut VideoDecoder| {
        while let Some(picture) = decoder.next_picture() {
            let luma = picture.planes[0];
            let pixel = |x: u32, y: u32| luma.data[y as usize * luma.stride + x as usize];
            let middle = SIDE / 2;
            levels.push((
                picture.time_ns,
                [
                    pixel(LEFT + middle, TOP + middle),
                    pixel(LEFT + SIDE + 14, TOP + middle),
                    pixel(WIDTH - 2, HEIGHT - 2),
                ],
            ));
        }
    };
    while let Some(packet) = file.next_packet().unwrap() {
        decoder.decode(packet.data, packet.time_ns).unwrap();
        take(&mut decoder);
    }
    decoder.flush();
    take(&mut decoder);
    levels
}

/// Checks which pictures have the area in black, and that nothing else changed.
fn assert_hidden(path: &Path, hidden: impl Fn(u8) -> bool, message: &str) {
    let is_near = |level: u8, expected: u8| level.abs_diff(expected) <= 6;
    let levels = levels(path);
    assert_eq!(levels.len(), PICTURES.into(), "{message}");
    for (index, (time_ns, [inside, beside, corner])) in (0..PICTURES).zip(levels) {
        let expected = if hidden(index) { 0 } else { level(index) };
        assert_eq!(time_ns, time(index), "{message}");
        assert!(is_near(inside, expected), "{message}, picture {index}: {inside}");
        assert!(is_near(beside, level(index)), "{message}, picture {index}: {beside}");
        assert!(is_near(corner, level(index)), "{message}, picture {index}: {corner}");
    }
}

fn packets(path: &Path) -> Vec<Vec<u8>> {
    let mut file = VideoFile::open(path).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = file.next_packet().unwrap() {
        packets.push(packet.data.to_vec());
    }
    packets
}

fn contains(file: &Path, content: &[u8]) -> bool {
    fs::read(file)
        .unwrap()
        .windows(content.len())
        .any(|window| window == content)
}

#[test]
fn areas_are_black_and_the_rest_stays() {
    for codec in codecs() {
        let input = TempFile::with(&format!("redact-{codec}"), &recording(codec));
        // Pictures 7 to 11, in the second and the third group.
        let (output, encoded) = hide(&input, &[area(time(7) + 101 * MS, time(11) + 1)]);
        assert_eq!(encoded, 10, "{codec}");
        assert_hidden(&output.0, |index| (7..=11).contains(&index), &codec.to_string());

        let copied = packets(&output.0);
        let originals = packets(&input.0);
        for (index, original) in originals.iter().enumerate() {
            if !(5..15).contains(&index) {
                assert_eq!(copied[index], *original, "{codec}, picture {index}");
            } else if (7..=11).contains(&index) {
                // It cannot be anywhere, for example between two others. Some are the same as one that is copied.
                let is_copied = originals[..5].contains(original) || originals[15..].contains(original);
                assert_eq!(contains(&output.0, original), is_copied, "{codec}, picture {index}");
            }
        }
    }
}

#[test]
fn whole_pictures_are_hidden_with_a_margin() {
    let codec = VideoCodec::Vp8;
    let input = TempFile::with("redact-times", &recording(codec));
    let cases = [
        // In the middle of a picture, for a very short time.
        (time(7) + 150 * MS, time(7) + 150 * MS + 1, 7..=7, 5),
        // At a key frame, whose previous picture can be the same: it is in the group before.
        (time(10), time(10) + 1, 9..=10, 10),
        (time(10) + 99 * MS, time(11), 9..=10, 10),
        (time(10) + 100 * MS, time(11), 10..=10, 5),
        (0, 1, 0..=0, 5),
        // Until the end, and after.
        (time(18), u64::MAX, 17..=19, 5),
        (0, u64::MAX, 0..=19, 20),
    ];
    for (start, end, hidden, expected) in cases {
        let (output, encoded) = hide(&input, &[area(start, end)]);
        assert_eq!(encoded, expected, "{start}");
        assert_hidden(&output.0, |index| hidden.contains(&index), &start.to_string());
    }
}

#[test]
fn areas_have_their_own_times_and_positions() {
    for codec in codecs() {
        let input = TempFile::with(&format!("redact-areas-{codec}"), &recording(codec));
        let areas = [
            area(time(2) + 101 * MS, time(3)),
            area(time(12) + 101 * MS, time(14)),
            // Another place, in between.
            RedactArea {
                x: 0,
                y: 0,
                width: 20,
                height: HEIGHT,
                ..area(0, time(18))
            },
        ];
        let (output, encoded) = hide(&input, &areas);
        assert_eq!(encoded, 20, "{codec}");
        assert_hidden(&output.0, |index| matches!(index, 2 | 12 | 13), &codec.to_string());

        let whole = RedactArea {
            x: 0,
            y: 0,
            width: WIDTH,
            height: HEIGHT,
            ..area(0, u64::MAX)
        };
        let (output, _) = hide(&input, &[whole]);
        assert!(levels_are_black(&output.0), "{codec}");
    }
}

#[test]
fn small_areas_are_accepted() {
    for codec in codecs() {
        let input = TempFile::with(&format!("redact-small-{codec}"), &recording(codec));
        for side in [1, 2, 5, 8, 16, 31] {
            // What is around is almost white.
            let small = |x, y| RedactArea {
                x,
                y,
                width: side,
                height: side,
                ..area(time(18), time(19))
            };
            hide(&input, &[small(0, 0), small(WIDTH - side, 0), small(75, 45)]);
        }
    }
}

fn levels_are_black(path: &Path) -> bool {
    levels(path)
        .iter()
        .all(|(_, levels)| levels.iter().all(|level| *level <= 6))
}

#[test]
fn pictures_of_another_size_are_entirely_black() {
    let input = TempFile::with("redact-size", &recording(VideoCodec::Vp9));
    let mut other = area(time(5) + 101 * MS, time(7));
    other.picture_size = Some((WIDTH * 2, HEIGHT));
    let (output, _) = hide(&input, &[other]);
    let levels = levels(&output.0);
    for (time_ns, levels) in &levels {
        let is_black = levels.iter().all(|level| *level <= 6);
        assert_eq!(is_black, *time_ns == time(5), "{time_ns}: {levels:?}");
    }
    // The second black picture is the same as the first one.
    assert_eq!(levels.len(), usize::from(PICTURES) - 1);
    assert!(levels.iter().all(|(time_ns, _)| *time_ns != time(6)));
}

/// Recording where somebody types in the area: `text` chooses the letters. Somewhere else, something appears in picture 12.
fn typing(codec: VideoCodec, text: u32) -> Vec<u8> {
    let packets = encode_with(codec, |index, x, y| {
        let is_letter = (LEFT + 2..LEFT + 2 + u32::from(index) * 2).contains(&x) && (TOP + 20..TOP + 32).contains(&y);
        if is_letter && (x * 7 + y * text) % 5 < 2 {
            20
        } else if index >= 12 && (120..122).contains(&x) && (70..82).contains(&y) {
            250
        } else {
            // Edges and slopes, which an encoder improves with each picture.
            let line = if (x / 5 + y / 9) % 3 == 0 { 60 } else { 0 };
            u8::try_from(90 + (x + y) / 4 + line).unwrap()
        }
    });
    recording_of(codec, &packets)
}

#[test]
fn pictures_where_only_the_area_changes_are_left_out() {
    for codec in codecs() {
        for text in [3, 4] {
            let input = TempFile::with(&format!("redact-typing-{codec}-{text}"), &typing(codec, text));
            let duration_ns = Redactor::open(&input.0).unwrap().duration_ns();
            // From picture 1 to 17, with the margin.
            let typed = area(time(2), time(18));
            // This one is from picture 7 to 8.
            let other = RedactArea {
                x: 0,
                y: 0,
                ..area(time(7) + 101 * MS, time(9))
            };
            let cases = [
                // Key frames stay, and the change.
                (&[typed][..], &[0, 1, 5, 10, 12, 15, 18, 19][..]),
                // A picture that hides less or more than the last one stays.
                (&[typed, other][..], &[0, 1, 5, 7, 9, 10, 12, 15, 18, 19][..]),
            ];
            for (areas, kept) in cases {
                let message = format!("{codec}, text {text}, {} areas", areas.len());
                let mut redactor = Redactor::open(&input.0).unwrap();
                areas.iter().for_each(|area| redactor.add_area(area).unwrap());
                let (output, summary) = run(&redactor, &input.0);
                let summary = summary.unwrap();
                let times: Vec<u64> = levels(&output.0).iter().map(|(time_ns, _)| *time_ns).collect();
                let expected: Vec<u64> = kept.iter().map(|index| time(*index)).collect();
                assert_eq!(times, expected, "{message}");
                assert_eq!(summary.encoded_pictures, kept.len() as u64, "{message}");
                assert_eq!(
                    summary.left_out_pictures,
                    u64::from(PICTURES) - kept.len() as u64,
                    "{message}"
                );
                assert_eq!(
                    Redactor::open(&output.0).unwrap().duration_ns(),
                    duration_ns,
                    "{message}"
                );
            }
        }
    }
}

/// Recording with VP8, events every second, chapters and tags.
fn with_texts() -> Vec<u8> {
    let video = encode(VideoCodec::Vp8);
    let (mut header, track) = webm_header(VideoCodec::Vp8, &video[0].data);
    let text = header.add_track(Track::text(TextKind::Metadata)).unwrap();
    for (index, start_ms) in [0, 1_000, 3_000].into_iter().enumerate() {
        let mut chapter = Chapter::new(start_ms * MS, &format!("chapter{index}"));
        chapter.uid = Some(index as u64 + 1);
        header.chapters.push(chapter);
        let mut tag = Tag::new("COMMENT", &format!("about{index}"));
        tag.targets.push(TagTarget::Chapter(index as u64 + 1));
        header.tags.push(tag);
    }
    header.title = Some(b"title".to_vec());
    header.tags.push(Tag::new("USER", "somebody"));
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (index, packet) in video.iter().enumerate() {
        muxer.write_frame(frame(track, packet)).unwrap();
        if index % 5 == 0 {
            // From 0, 1, 2 and 3 s, for half a second.
            let content = format!("event{}", index / 5);
            let cue = TextCue::new(&content);
            muxer.write_text(text, packet.time_ns, Some(500 * MS), &cue).unwrap();
        }
    }
    muxer.finalize().unwrap().into_inner()
}

#[test]
fn texts_are_counted_or_removed() {
    let input = TempFile::with("redact-texts", &with_texts());
    let has = |output: &TempFile, texts: [&str; 11]| texts.map(|text| contains(&output.0, text.as_bytes()));
    let texts = [
        "event0", "event1", "event2", "event3", "chapter0", "chapter1", "chapter2", "about0", "about1", "title",
        "somebody",
    ];
    assert_eq!(has(&input, texts), [true; 11]);

    // The third event and the second chapter have a part in this time.
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.add_area(&area(2_200 * MS, 2_800 * MS)).unwrap();
    let (output, result) = run(&redactor, &input.0);
    assert_eq!(result.unwrap().remaining_texts, 2);
    assert_eq!(has(&output, texts), [true; 11]);

    redactor.remove_texts(2_550 * MS..2_600 * MS).unwrap();
    let (output, result) = run(&redactor, &input.0);
    assert_eq!(result.unwrap().remaining_texts, 0);
    let expected = [true, true, false, true, true, false, true, true, false, true, true];
    assert_eq!(has(&output, texts), expected);

    // Without an area, the pictures are copied.
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.remove_tags();
    let (output, result) = run(&redactor, &input.0);
    assert_eq!(result.unwrap(), RedactSummary::default());
    let expected = [true, true, true, true, true, true, true, false, false, false, false];
    assert_eq!(has(&output, texts), expected);
    assert_eq!(packets(&output.0), packets(&input.0));
    let reader = Reader::new(fs::File::open(&output.0).unwrap()).unwrap();
    let titles = |chapter: &Chapter| {
        chapter
            .titles
            .iter()
            .map(|title: &ChapterTitle| title.text.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&reader.header().chapters[0]), [b"chapter0".to_vec()]);
}

#[test]
fn removed_texts_are_not_in_the_list() {
    let check = |file: &TempFile| check_event_list(fs::File::open(&file.0).unwrap()).unwrap();
    let count = |file: &TempFile, text: &str| {
        let data = fs::read(&file.0).unwrap();
        data.windows(text.len())
            .filter(|bytes| *bytes == text.as_bytes())
            .count()
    };
    for list in List::ALL {
        let input = TempFile::with("redact-list", &event_lists::recording(list, None));
        let (expected, counts) = match list {
            List::Right => (EventListCheck::Right, [2, 2, 2, 2, 0, 0, 0, 0, 0]),
            List::OtherTexts => (EventListCheck::Wrong, [1, 1, 1, 1, 1, 1, 1, 1, 0]),
            List::OneMore => (EventListCheck::Wrong, [2, 2, 2, 2, 0, 0, 0, 0, 1]),
        };
        assert_eq!(check(&input), expected);
        assert_eq!(event_lists::TEXTS.map(|text| count(&input, text)), counts, "{list:?}");
        // A player shows this list, even if it is wrong.
        let mut reader = Reader::new(fs::File::open(&input.0).unwrap()).unwrap();
        assert!(reader.event_list().unwrap().is_some());

        // Only the third event has a part in this time.
        for has_area in [false, true] {
            let mut redactor = Redactor::open(&input.0).unwrap();
            redactor.remove_texts(2_200 * MS..2_300 * MS).unwrap();
            if has_area {
                redactor.add_area(&area(2_200 * MS, 2_300 * MS)).unwrap();
            }
            let (output, result) = run(&redactor, &input.0);
            assert_eq!(result.unwrap().remaining_texts, 0);
            // Once between the pictures, and once in the new list.
            let counts = event_lists::TEXTS.map(|text| count(&output, text));
            assert_eq!(counts, [2, 2, 0, 2, 0, 0, 0, 0, 0], "{list:?}");
            assert_eq!(check(&output), EventListCheck::Right);
        }
    }
}

#[test]
fn other_styles_keep_the_average() {
    for codec in codecs() {
        // Narrow lines, black and white, that become grey.
        let lines = encode_with(
            codec,
            |index, x, _| if (x + u32::from(index)) % 2 == 0 { 40 } else { 200 },
        );
        let input = TempFile::with(&format!("redact-style-{codec}"), &recording_of(codec, &lines));
        for style in [RedactStyle::BlurNotSafe, RedactStyle::SquaresNotSafe] {
            let mut redactor = Redactor::open(&input.0).unwrap();
            redactor
                .add_area(&RedactArea {
                    style,
                    ..area(time(2), time(9))
                })
                .unwrap();
            // Black wins where two areas are at the same place.
            let black = RedactArea {
                x: LEFT + 20,
                y: TOP + 20,
                width: 60,
                height: 20,
                ..area(time(2), time(9))
            };
            redactor.add_area(&black).unwrap();
            let (output, result) = run(&redactor, &input.0);
            // Nothing is left out, since the changes can be seen.
            assert_eq!(result.unwrap().left_out_pictures, 0);
            let mut file = VideoFile::open(&output.0).unwrap();
            let mut decoder = VideoDecoder::new(codec, 1);
            for _ in 0..4 {
                let packet = file.next_packet().unwrap().unwrap();
                decoder.decode(packet.data, packet.time_ns).unwrap();
            }
            let mut last = None;
            while let Some(picture) = decoder.next_picture() {
                let plane = picture.planes[0];
                last = Some(
                    [(LEFT + 9, TOP + 9), (LEFT + 40, TOP + 30)]
                        .map(|(x, y)| plane.data[y as usize * plane.stride + x as usize]),
                );
            }
            let [other, black] = last.unwrap();
            assert!((100..=140).contains(&other), "{codec}, {style:?}: {other}");
            assert!(black <= 16, "{codec}, {style:?}: {black}");
        }
    }
}

/// Samples of a packet of 20 ms.
const PACKET_LEN: usize = 960;

/// Recording of 3 s with a sound like a voice.
fn with_sound(application: Application, bitrate: u32) -> Vec<u8> {
    let video = encode(VideoCodec::Vp8);
    let (mut header, video_track) = webm_header(VideoCodec::Vp8, &video[0].data);
    let mut encoder = xmf_opus::Encoder::new(SampleRate::Hz48000, Channels::Mono, application);
    let mut settings = encoder.settings().clone();
    settings.bitrate = Bitrate::BitsPerSecond(bitrate);
    encoder.set_settings(settings);
    let head = StreamHeader::new(SampleRate::Hz48000, Channels::Mono, encoder.lookahead());
    let mut track = Track::audio(CodecId::Opus, 48_000.0, 1);
    track.codec_private = Some(head.to_bytes().to_vec());
    track.codec_delay_ns = head.codec_delay_ns();
    let sound_track = header.add_track(track).unwrap();

    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    let mut video = video.iter().peekable();
    let mut phase = 0.0f32;
    for index in 0..150u16 {
        let time_ns = u64::from(index) * 20 * MS;
        while let Some(packet) = video.next_if(|packet| packet.time_ns <= time_ns) {
            muxer.write_frame(frame(video_track, packet)).unwrap();
        }
        let samples = [(); PACKET_LEN].map(|()| {
            phase = (phase + 180.0 / 48_000.0).fract();
            (1..8u8)
                .map(|harmonic| (phase * f32::from(harmonic) * std::f32::consts::TAU).sin() / f32::from(harmonic))
                .sum::<f32>()
                * 0.2
        });
        let mut packet = [0; 1500];
        let len = encoder.encode(&samples, &mut packet).unwrap();
        let sound = Frame {
            track: sound_track,
            timestamp_ns: time_ns,
            is_keyframe: true,
            discard_padding_ns: None,
            data: &packet[..len],
        };
        muxer.write_frame(sound).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

/// Returns the packets of the sound with their times, and all the samples.
fn sound(path: &Path) -> (Vec<(u64, Vec<u8>)>, Vec<f32>) {
    let mut file = Reader::new(fs::File::open(path).unwrap()).unwrap();
    let track = file.header().tracks[1].clone();
    let number = file.header().track_number(1);
    let mut decoder = AudioDecoder::new(AudioCodec::Opus, &track.codec_private.unwrap(), track.codec_delay_ns).unwrap();
    let (mut packets, mut samples) = (Vec::new(), Vec::new());
    let mut out = vec![0f32; decoder.max_packet_len()];
    while let Some(packet) = file.next_frame().unwrap() {
        if Some(packet.frame.track) == number {
            let time_ns = packet.frame.timestamp_ns;
            let len = decoder.decode(packet.frame.data, time_ns, 0, &mut out).unwrap().len;
            samples.extend_from_slice(&out[..len]);
            packets.push((time_ns, packet.frame.data.to_vec()));
        }
    }
    (packets, samples)
}

/// Returns the largest sample, from a time in milliseconds to another one.
fn loudest(samples: &[f32], from_ms: usize, to_ms: usize) -> f32 {
    let samples = &samples[from_ms * 48..to_ms * 48];
    samples.iter().fold(0.0, |loudest, sample| loudest.max(sample.abs()))
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn sound_can_be_silent() {
    let voice = Application::Voice;
    for (application, bitrate) in [(Application::Audio, 64_000), (voice, 24_000), (voice, 12_000)] {
        let name = format!("redact-sound-{bitrate}");
        let input = TempFile::with(&name, &with_sound(application, bitrate));
        let mut redactor = Redactor::open(&input.0).unwrap();
        redactor.silence_sound(1_000 * MS..2_000 * MS).unwrap();
        let (output, result) = run(&redactor, &input.0);
        assert_eq!(result.unwrap(), RedactSummary::default());
        assert_eq!(packets(&output.0), packets(&input.0));

        let ((old, old_samples), (new, samples)) = (sound(&input.0), sound(&output.0));
        assert_eq!(old.len(), new.len());
        assert_eq!(old_samples.len(), samples.len());
        for ((time_ns, old), (new_time_ns, new)) in old.iter().zip(&new) {
            assert_eq!(time_ns, new_time_ns);
            // They are heard 6.5 ms earlier. One more on each side is silent, since the decoder mixes it with the next one: without
            // this, the first 20 ms after the silence have a part of the hidden sound.
            let is_silent = (980 * MS..=2_020 * MS).contains(time_ns);
            assert_eq!(new == &[0xf8, 0xff, 0xfe], is_silent, "{bitrate}, {time_ns}");
            assert_eq!(old == new, !is_silent, "{bitrate}, {time_ns}");
        }
        assert!(loudest(&old_samples, 1_000, 2_000) > 0.1);
        assert!(loudest(&samples, 1_000, 2_000) < 1e-3, "{bitrate}");
        assert!(loudest(&samples, 2_100, 2_900) > 0.1, "{bitrate}");
    }
}

#[test]
fn only_opus_can_be_silent() {
    let video = encode(VideoCodec::Vp8);
    // Six channels are several streams in a packet.
    let surround = [
        b"OpusHead\x01\x06\0\0\x80\xBB\0\0\0\0\x01".as_slice(),
        &[4, 2, 0, 4, 1, 2, 3, 5],
    ]
    .concat();
    for (codec, private) in [(CodecId::Vorbis, b"private".to_vec()), (CodecId::Opus, surround)] {
        let (mut header, track) = webm_header(VideoCodec::Vp8, &video[0].data);
        let mut sound = Track::audio(codec, 48_000.0, 2);
        sound.codec_private = Some(private);
        header.add_track(sound).unwrap();
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        muxer.write_frame(frame(track, &video[0])).unwrap();
        muxer.write_frame(frame(track, &video[1])).unwrap();
        let input = TempFile::with("redact-other-sound", &muxer.finalize().unwrap().into_inner());
        let mut redactor = Redactor::open(&input.0).unwrap();
        let result = redactor.silence_sound(0..MS);
        assert!(matches!(
            result,
            Err(RedactError::Rewrite(RewriteError::Unsupported(_)))
        ));
    }

    // Without sound, there is nothing to do.
    let input = TempFile::with("redact-no-sound", &recording(VideoCodec::Vp8));
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.silence_sound(0..u64::MAX).unwrap();
    let (output, result) = run(&redactor, &input.0);
    result.unwrap();
    assert_eq!(packets(&output.0), packets(&input.0));
    assert!(matches!(redactor.silence_sound(0..0), Err(RedactError::InvalidTime)));
}

/// Makes an MP4 file whose header is changed. It has an event if the header has a track for them.
fn mp4(change: impl FnOnce(&mut xmf_mp4::MovieHeader)) -> Vec<u8> {
    let mut header = xmf_mp4::MovieHeader::new(xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264));
    change(&mut header);
    let has_events = header.events;
    let mut muxer = xmf_mp4::Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &encode(VideoCodec::H264) {
        let frame = xmf_mp4::Frame::video(packet.time_ns, packet.is_key_frame, &packet.data);
        muxer.write_frame(frame).unwrap();
        if has_events && packet.time_ns == time(3) {
            muxer.write_event(packet.time_ns, "window", "secret").unwrap();
        }
    }
    muxer.finalize_at(time(PICTURES)).unwrap().into_inner()
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn nothing_of_an_mp4_file_is_lost_without_a_word() {
    let with_tags = mp4(|header| header.tags = vec![("USER".into(), "somebody".into())]);
    let input = TempFile::with("redact-mp4-tags", &with_tags);
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.add_area(&area(time(2), time(3))).unwrap();
    let (output, result) = run(&redactor, &input.0);
    result.unwrap();
    assert!(contains(&output.0, b"somebody"));
    redactor.remove_tags();
    let (output, result) = run(&redactor, &input.0);
    result.unwrap();
    assert!(!contains(&output.0, b"somebody"));

    let input = TempFile::with("redact-mp4-events", &mp4(|header| header.events = true));
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.add_area(&area(time(2), time(3))).unwrap();
    let (output, result) = run(&redactor, &input.0);
    result.unwrap();
    assert!(contains(&output.0, b"secret"));
    redactor.remove_texts(time(2)..time(5)).unwrap();
    let (output, result) = run(&redactor, &input.0);
    result.unwrap();
    assert!(!contains(&output.0, b"secret"));
}

#[test]
fn groups_before_with_a_hidden_frame_are_encoded() {
    let mut video: Vec<Packet> = encode(VideoCodec::Vp8);
    // The flag that tells that the frame is shown.
    video[8].data[0] &= !0x10;
    let (header, track) = webm_header(VideoCodec::Vp8, &video[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    video
        .iter()
        .for_each(|packet| muxer.write_frame(frame(track, packet)).unwrap());
    let input = TempFile::with("redact-hidden", &muxer.finalize().unwrap().into_inner());

    let hidden_frame = &video[8].data[video[8].data.len() / 2..];
    assert!(contains(&input.0, hidden_frame));
    // The area is in the third or in the fourth group, but the second one has the frame. An encoder can look that far ahead.
    for index in [11, 16] {
        let (output, encoded) = hide(&input, &[area(time(index), time(index + 1))]);
        assert_eq!(encoded, u64::from(KEY_FRAMES) * 2 - 1);
        assert!(!contains(&output.0, hidden_frame));
    }
    // It cannot have what comes before it.
    let (output, encoded) = hide(&input, &[area(time(1), time(2))]);
    assert_eq!(encoded, KEY_FRAMES.into());
    assert!(contains(&output.0, hidden_frame));
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn mistakes_are_errors() {
    let input = TempFile::with("redact-errors", &recording(VideoCodec::H264));
    let mut redactor = Redactor::open(&input.0).unwrap();
    assert_eq!(redactor.size(), (WIDTH, HEIGHT));
    assert_eq!(redactor.duration_ns(), Some(time(PICTURES)));
    assert!(matches!(run(&redactor, &input.0).1, Err(RedactError::Nothing)));

    let right = area(0, time(1));
    for (x, y, width, height) in [
        (WIDTH - 1, 0, 2, 2),
        (0, HEIGHT, 1, 1),
        (0, 0, 0, 2),
        (0, 0, 2, 0),
        (u32::MAX, 0, 2, 2),
        (0, 1, 1, u32::MAX),
    ] {
        let area = RedactArea {
            x,
            y,
            width,
            height,
            ..right
        };
        assert!(
            matches!(redactor.add_area(&area), Err(RedactError::InvalidArea)),
            "{area:?}"
        );
    }
    for (start, end) in [(1, 1), (2, 1), (time(PICTURES), u64::MAX)] {
        let result = redactor.add_area(&area(start, end));
        assert!(matches!(result, Err(RedactError::InvalidTime)), "{start}");
        let result = redactor.remove_texts(start..end);
        assert!(matches!(result, Err(RedactError::InvalidTime)), "{start}");
    }

    redactor.add_area(&right).unwrap();
    let before = fs::read(&input.0).unwrap();
    let result = redactor.run(&input.0, |_| ControlFlow::Continue(()));
    assert!(matches!(result, Err(RedactError::Rewrite(RewriteError::Create(_)))));
    assert_eq!(fs::read(&input.0).unwrap(), before);

    let missing = Redactor::open(input.0.with_extension("missing"));
    assert!(matches!(
        missing,
        Err(RedactError::Rewrite(RewriteError::Input(Error::Open(_))))
    ));
}

#[test]
fn it_can_be_stopped_at_any_time() {
    let input = TempFile::with("redact-stop", &recording(VideoCodec::Vp9));
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.add_area(&area(time(7), time(8))).unwrap();
    let output = TempFile::new("redact-stopped");
    fs::write(&output.0, b"another file").unwrap();
    let mut steps = 0;
    let mut last = 0;
    let summary = redactor.run(&output.0, |progress| {
        assert!(progress.done >= last && progress.done <= progress.total);
        last = progress.done;
        steps += 1;
        ControlFlow::Continue(())
    });
    assert_eq!(summary.unwrap().encoded_pictures, 5);
    assert_eq!(last, 1_000_000_000);

    fs::write(&output.0, b"another file").unwrap();
    for stop in 0..steps {
        let mut step = 0;
        let result = redactor.run(&output.0, |_| {
            step += 1;
            if step > stop {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        assert!(
            matches!(result, Err(RedactError::Rewrite(RewriteError::Cancelled))),
            "{stop}"
        );
        assert_eq!(fs::read(&output.0).unwrap(), b"another file", "{stop}");
    }
}

#[test]
fn areas_after_an_unknown_end_are_refused() {
    let video = encode(VideoCodec::Vp8);
    let (header, track) = webm_header(VideoCodec::Vp8, &video[0].data);
    let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
    video
        .iter()
        .for_each(|packet| muxer.write_frame(frame(track, packet)).unwrap());
    let input = TempFile::with("redact-live", &muxer.finalize().unwrap());
    let mut redactor = Redactor::open(&input.0).unwrap();
    assert_eq!(redactor.duration_ns(), None);

    // The last picture has no known end.
    redactor.add_area(&area(time(PICTURES - 1), u64::MAX)).unwrap();
    let (output, result) = run(&redactor, &input.0);
    assert_eq!(result.unwrap().encoded_pictures, 5);
    assert_hidden(&output.0, |index| index >= 18, "live");

    redactor.add_area(&area(time(PICTURES + 5), u64::MAX)).unwrap();
    drop(output);
    assert!(matches!(run(&redactor, &input.0).1, Err(RedactError::InvalidTime)));
}

/// The picture before lost ones stays on the screen, so it would be shown in the time of the area.
#[test]
fn lost_pictures_can_prevent_the_copy() {
    for codec in codecs() {
        let mut video = encode(codec);
        // Only the start of a key frame, so the pictures up to the next one are lost.
        let len = video[5].data.len();
        video[5].data.truncate(len / 2);
        let input = TempFile::with(&format!("redact-lost-{codec}"), &recording_of(codec, &video));
        let mut redactor = Redactor::open(&input.0).unwrap();
        redactor.add_area(&area(time(6), time(8))).unwrap();
        let (output, result) = run(&redactor, &input.0);
        if codec == VideoCodec::Av1 {
            // This does not look like a key frame any more, so the group before goes on, and it is encoded again.
            assert_eq!(result.unwrap().lost_pictures, 5);
            let levels = levels(&output.0);
            let (_, [inside, beside, _]) = levels.iter().find(|(time_ns, _)| *time_ns == time(4)).unwrap();
            assert!(*inside <= 6 && beside.abs_diff(level(4)) <= 6);
        } else {
            assert!(matches!(result, Err(RedactError::LostPictures)), "{codec}: {result:?}");
        }

        // They do not matter elsewhere.
        let mut redactor = Redactor::open(&input.0).unwrap();
        redactor.add_area(&area(time(12), time(13))).unwrap();
        let (output, result) = run(&redactor, &input.0);
        assert!(result.is_ok(), "{codec}: {result:?}");
        assert!(output.0.exists(), "{codec}");
    }
}

/// Changes the size of the block that has this frame, so that it ends at `end`.
fn move_block_end(file: &mut [u8], frame: &[u8], end: usize) {
    const HEAD_LEN: usize = 4;
    let start = file.windows(frame.len()).position(|bytes| bytes == frame).unwrap() - HEAD_LEN;
    let encode = |size: usize, len: usize| (size as u64 | 1 << (7 * len)).to_be_bytes()[8 - len..].to_vec();
    let old = |len: usize| [&[0xA3], &encode(frame.len() + HEAD_LEN, len)[..]].concat();
    let len = (1..=8).find(|len| file[..start].ends_with(&old(*len))).unwrap();
    assert!(end - start < 1 << (7 * len));
    file[start - len..start].copy_from_slice(&encode(end - start, len));
}

/// The data of a frame with a wrong size has what follows in the file. It must not be in the copy.
#[test]
fn texts_in_a_damaged_frame_are_not_copied() {
    const TEXT: &[u8] = b"event2";
    let video = encode(VideoCodec::Vp8);
    let file = with_texts();
    let text = file.windows(TEXT.len()).position(|bytes| bytes == TEXT).unwrap();
    // The event comes after the picture of the same time.
    for end in [text + 1, text + 3, text + TEXT.len(), text + TEXT.len() + 5] {
        let mut damaged = file.clone();
        move_block_end(&mut damaged, &video[10].data, end);
        let input = TempFile::with("redact-damaged-frame", &damaged);
        // Neither the pictures nor the sound need to be hidden.
        let mut redactor = Redactor::open(&input.0).unwrap();
        redactor.remove_texts(1_900 * MS..2_600 * MS).unwrap();
        let (_, result) = run(&redactor, &input.0);
        assert!(matches!(result, Err(RedactError::LostPictures)), "{end}: {result:?}");
    }
}

/// The group before an area is copied, and its last frame can have the start of the first picture to hide.
#[test]
fn pictures_in_a_damaged_frame_are_not_copied() {
    // H.264 is only in MP4 files.
    for codec in codecs().filter(|codec| *codec != VideoCodec::H264) {
        let mut video = encode(codec);
        assert!(video[5].is_key_frame);
        let file = recording_of(codec, &video);
        let position = |packet: &Packet| {
            let data = &packet.data;
            file.windows(data.len()).position(|bytes| bytes == data).unwrap()
        };
        let (last, key) = (position(&video[4]), position(&video[5]));
        let (last_len, key_len) = (video[4].data.len(), video[5].data.len());
        for len in [24, key_len / 2, key_len] {
            // The size of this block has one byte, so it cannot be changed in the file. A reader returns the same data here.
            video[4].data = file[last..key + len].to_vec();
            let input = TempFile::with(&format!("redact-damaged-{codec}"), &recording_of(codec, &video));
            let mut redactor = Redactor::open(&input.0).unwrap();
            redactor.add_area(&area(time(6), time(8))).unwrap();
            let (output, result) = run(&redactor, &input.0);
            if codec == VideoCodec::Av1 {
                // The decoder refuses this frame, so its group is encoded again.
                assert_eq!(result.unwrap().lost_pictures, 1, "{len}");
                let start = &file[last + last_len..key + 16];
                let has_start = |packet: &Vec<u8>| packet.windows(start.len()).any(|bytes| bytes == start);
                assert!(!packets(&output.0).iter().any(has_start), "{len}");
            } else {
                assert!(
                    matches!(result, Err(RedactError::LostPictures)),
                    "{codec}, {len}: {result:?}"
                );
            }
        }
    }
}

/// The pictures of these codecs do not have their size in an MP4 file, so they can go on over an event.
#[test]
fn events_in_a_damaged_picture_of_an_mp4_file_are_not_copied() {
    let mut track = xmf_mp4::VideoTrack::new(xmf_mp4::Codec::Vp8);
    track.size = Some(xmf_mp4::Dimensions::new(WIDTH, HEIGHT));
    let mut header = xmf_mp4::MovieHeader::new(track);
    header.events = true;
    // Two lines after an empty one look like an event in another packet, and must be accepted.
    let text = "first line\n\nsecond line\nthird line, which is longer";
    for is_damaged in [false, true] {
        let mut muxer = xmf_mp4::Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
        for (index, packet) in encode(VideoCodec::Vp8).iter_mut().enumerate() {
            if is_damaged && index == 3 {
                packet.data.extend_from_slice(b"\0\x0Dwindow\nsecret");
            }
            let frame = xmf_mp4::Frame::video(packet.time_ns, packet.is_key_frame, &packet.data);
            muxer.write_frame(frame).unwrap();
            if index == 3 {
                muxer.write_event(packet.time_ns, "window", text).unwrap();
            }
        }
        let file = muxer.finalize_at(time(PICTURES)).unwrap().into_inner();
        let input = TempFile::with("redact-damaged-mp4", &file);
        let mut redactor = Redactor::open(&input.0).unwrap();
        redactor.add_area(&area(time(12), time(13))).unwrap();
        let (_, result) = run(&redactor, &input.0);
        if is_damaged {
            assert!(matches!(result, Err(RedactError::LostPictures)), "{result:?}");
        } else {
            result.unwrap();
        }
    }
}

/// In a live file, the last frame can go up to the end of the file, over the list of the events and the tags.
#[test]
fn the_end_of_a_file_in_a_damaged_frame_is_not_copied() {
    const CLUSTER: [u8; 4] = [0x1F, 0x43, 0xB6, 0x75];
    const MARK: &[u8] = b"CADEAU_EVENTS";
    let video = encode(VideoCodec::Vp8);
    let mut file = event_lists::recording(List::Right, None);
    // The sizes of the clusters become unknown.
    let clusters: Vec<usize> = (0..file.len() - 12)
        .filter(|start| file[*start..].starts_with(&CLUSTER))
        .collect();
    for start in clusters {
        // The seek head has this too, with another size.
        if file[start + 4] == 1 {
            file[start + 5..start + 12].fill(0xFF);
        }
    }
    let list = file.windows(MARK.len()).position(|bytes| bytes == MARK).unwrap();
    let text = list + file[list..].windows(6).position(|bytes| bytes == b"event2").unwrap();
    move_block_end(&mut file, &video.last().unwrap().data, text + 6);
    let input = TempFile::with("redact-damaged-end", &file);
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.remove_texts(1_900 * MS..2_600 * MS).unwrap();
    let (_, result) = run(&redactor, &input.0);
    assert!(matches!(result, Err(RedactError::LostPictures)), "{result:?}");
}

#[test]
fn errors_tell_what_happened() {
    let error = RedactError::Rewrite(RewriteError::Encode(EncodeError::Failed));
    assert!(std::error::Error::source(&error).is_some());
    assert_eq!(
        RedactError::NotHidden.to_string(),
        "an area, some sound or a text is not hidden in the copy"
    );
}

/// Makes a recording that is said to be transparent. `alpha` gives the transparency of a pixel, as in `encode_with`.
fn with_layer(codec: VideoCodec, alpha: impl Fn(u8, u32, u32) -> u8, has_layer: impl Fn(u8) -> bool) -> Vec<u8> {
    let video = encode(codec);
    let layers = encode_with(codec, alpha);
    let (mut header, track) = webm_header(codec, &video[0].data);
    header.tracks[0].video_settings_mut().unwrap().has_alpha = true;
    header.tracks[0].max_block_addition_id = 4;
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (index, (packet, layer)) in (0..PICTURES).zip(video.iter().zip(layers)) {
        let layer = BlockAddition {
            id: 1,
            data: layer.data,
        };
        let other = BlockAddition {
            id: 4,
            data: b"other".to_vec(),
        };
        let additions = [other, layer];
        let mut packet = xmf_webm::Packet::new(frame(track, packet));
        packet.additions = &additions[..if has_layer(index) { 2 } else { 1 }];
        muxer.write_packet(packet).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

/// Returns whether a file says that it is transparent, and the IDs of the additional data of each picture.
fn layers(path: &Path) -> (bool, Vec<Vec<u64>>) {
    let mut reader = Reader::new(fs::File::open(path).unwrap()).unwrap();
    let TrackSettings::Video(video) = &reader.header().tracks[0].settings else {
        unreachable!()
    };
    let is_transparent = video.has_alpha;
    let mut ids = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        ids.push(packet.additions.iter().map(|addition| addition.id).collect());
    }
    (is_transparent, ids)
}

#[test]
fn opaque_layers_are_dropped() {
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
        for (name, has_layer) in [("all", (|_| true) as fn(u8) -> bool), ("some", |index| index < 7)] {
            let data = with_layer(codec, |_, _, _| 255, has_layer);
            let input = TempFile::with(&format!("redact-opaque-{name}-{codec}"), &data);
            let (output, encoded) = hide(&input, &[area(time(7) + 101 * MS, time(11) + 1)]);
            assert_eq!(encoded, 10, "{codec}, {name}");
            assert_hidden(
                &output.0,
                |index| (7..=11).contains(&index),
                &format!("{codec}, {name}"),
            );
            let (is_transparent, ids) = layers(&output.0);
            assert!(!is_transparent, "{codec}, {name}");
            for (index, ids) in ids.iter().enumerate() {
                // The groups that are not encoded again keep the rest.
                let expected: &[u64] = if (5..15).contains(&index) { &[] } else { &[4] };
                assert_eq!(ids, expected, "{codec}, {name}, picture {index}");
            }
        }
    }
}

#[test]
fn transparent_pictures_are_refused_unless_asked() {
    let hidden = area(time(7) + 101 * MS, time(11) + 1);
    // Far from the time of the area: the last picture, in one corner.
    let hole = |index, x, y| {
        if index == PICTURES - 1 && x < 8 && y < 8 {
            0
        } else {
            255
        }
    };
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9] {
        for (name, data) in [
            ("hole", with_layer(codec, hole, |_| true)),
            ("faint", with_layer(codec, |_, _, _| 240, |_| true)),
        ] {
            let input = TempFile::with(&format!("redact-transparent-{name}-{codec}"), &data);
            let mut redactor = Redactor::open(&input.0).unwrap();
            redactor.add_area(&hidden).unwrap();
            let (_, result) = run(&redactor, &input.0);
            assert!(
                matches!(result, Err(RedactError::Transparent)),
                "{codec}, {name}: {result:?}"
            );

            redactor.drop_transparency();
            let (output, result) = run(&redactor, &input.0);
            assert_eq!(result.unwrap().encoded_pictures, 10);
            assert_hidden(
                &output.0,
                |index| (7..=11).contains(&index),
                &format!("{codec}, {name}"),
            );
            let (is_transparent, ids) = layers(&output.0);
            assert!(
                !is_transparent && !ids.iter().flatten().any(|id| *id == 1),
                "{codec}, {name}"
            );
        }
    }
}

#[test]
fn layers_that_cannot_be_read_count_as_transparent() {
    let codec = VideoCodec::Vp8;
    // The first layer needs one that is not there.
    let data = with_layer(codec, |_, _, _| 255, |index| index > 0);
    let input = TempFile::with("redact-damaged-layer", &data);
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.add_area(&area(0, time(2))).unwrap();
    let (_, result) = run(&redactor, &input.0);
    assert!(matches!(result, Err(RedactError::Transparent)), "{result:?}");
}

#[test]
fn transparency_stays_without_an_area() {
    let data = with_layer(VideoCodec::Vp8, |_, x, _| if x < 40 { 0 } else { 255 }, |_| true);
    let input = TempFile::with("redact-still-transparent", &data);
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.remove_tags();
    let (output, result) = run(&redactor, &input.0);
    result.unwrap();
    assert_eq!(layers(&output.0), layers(&input.0));
    assert!(layers(&output.0).0);
    assert_eq!(packets(&output.0), packets(&input.0));
}

#[test]
fn progress_never_goes_back_with_layers() {
    let data = with_layer(VideoCodec::Vp8, |_, _, _| 255, |_| true);
    let input = TempFile::with("redact-layer-progress", &data);
    let mut redactor = Redactor::open(&input.0).unwrap();
    redactor.add_area(&area(0, time(2))).unwrap();
    let output = TempFile::new("redact-layer-progress-output");
    let mut parts = Vec::new();
    let result = redactor.run(&output.0, |progress| {
        parts.push(progress.done);
        assert!(progress.done <= progress.total);
        ControlFlow::Continue(())
    });
    result.unwrap();
    assert!(parts.windows(2).all(|pair| pair[0] <= pair[1]), "{parts:?}");
    assert_eq!(parts.first(), Some(&0));
    // It can be stopped while the layers are read.
    let mut calls = 0;
    let result = redactor.run(&output.0, |_| {
        calls += 1;
        if calls == 3 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    assert!(matches!(result, Err(RedactError::Rewrite(RewriteError::Cancelled))));
}
