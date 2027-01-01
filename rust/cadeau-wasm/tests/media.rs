//! Reads and decodes, and encodes with all the codecs.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used, clippy::similar_names)]
#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]

#[allow(dead_code)] // Only a part of it is needed here.
#[path = "../../xmf-media/tests/recordings/mod.rs"]
mod recordings;

use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use cadeau_wasm::pixels::PixelFormat;
use cadeau_wasm::{
    video_codec, video_codec_name, PictureDecoder, PictureEncoder, PictureEncoderOptions, RecordingReader,
    SoundDecoder, SoundEncoder, TrackCodec, TrackKind,
};
use recordings::{level, HEIGHT, KEY_FRAMES, PICTURES, STEP_NS, WIDTH};
use xmf_media::{AudioCodec, VideoCodec};

const CODECS: [VideoCodec; 4] = [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1, VideoCodec::H264];

const PACKET_NS: u64 = 20_000_000;

fn open(file: Vec<u8>) -> RecordingReader<Cursor<Vec<u8>>> {
    RecordingReader::new(Cursor::new(file)).unwrap()
}

/// Returns the time and the level of the pictures that are left.
fn levels(reader: &mut RecordingReader<Cursor<Vec<u8>>>, codec: VideoCodec) -> Vec<(u64, u8)> {
    let mut decoder = PictureDecoder::new(codec, &reader.tracks()[0].codec_private).unwrap();
    let mut levels = Vec::new();
    let mut take = |decoder: &mut PictureDecoder| {
        while let Some(picture) = decoder.next_picture() {
            assert_eq!((picture.width, picture.height), (WIDTH, HEIGHT));
            assert_eq!(picture.format(), Some("I420"));
            let pixels = decoder.pixels(PixelFormat::Rgba).unwrap();
            assert_eq!(pixels.len(), (4 * WIDTH * HEIGHT) as usize);
            assert_eq!(pixels[3], 255);
            let planes = decoder.planes().unwrap();
            assert_eq!(planes.len(), (WIDTH * HEIGHT * 3 / 2) as usize);
            assert!(planes[0].abs_diff(pixels[1]) <= 1);
            levels.push((picture.time_ns, pixels[1]));
        }
    };
    while let Some(frame) = reader.next_frame().unwrap() {
        decoder.decode(&frame.data, None, frame.time_ns).unwrap();
        take(&mut decoder);
    }
    decoder.flush();
    take(&mut decoder);
    levels
}

fn assert_levels(found: &[(u64, u8)], pictures: core::ops::Range<u8>) {
    assert_eq!(found.len(), pictures.len());
    for (&(time_ns, found), index) in found.iter().zip(pictures) {
        assert_eq!(time_ns, u64::from(index) * STEP_NS);
        assert!(found.abs_diff(level(index)) <= 3, "{found} for picture {index}");
    }
}

#[test]
fn recordings_of_all_codecs_can_be_played_and_sought() {
    for codec in CODECS {
        assert_eq!(video_codec(video_codec_name(codec)).unwrap(), codec);
        let mut reader = open(recordings::recording(codec));
        let is_mp4 = codec == VideoCodec::H264;
        assert_eq!(reader.container(), if is_mp4 { "mp4" } else { "webm" });
        let track = &reader.tracks()[0];
        assert_eq!(
            (track.kind, &track.codec),
            (TrackKind::Video, &TrackCodec::Video(codec))
        );
        assert_eq!(track.size, (WIDTH, HEIGHT));
        assert_levels(&levels(&mut reader, codec), 0..PICTURES);

        let key = 2 * KEY_FRAMES;
        let time_ns = u64::from(key) * STEP_NS;
        assert_eq!(reader.seek(time_ns + STEP_NS).unwrap(), Some(time_ns));
        assert_levels(&levels(&mut reader, codec), key..PICTURES);
    }
}

#[test]
fn encoded_pictures_can_be_decoded() {
    for codec in CODECS {
        // One of the sizes is odd.
        for (width, height) in [(64, 48), (65, 47)] {
            let options = PictureEncoderOptions::new(codec, width, height);
            let mut encoder = PictureEncoder::new(&options).unwrap();
            let mut decoder = PictureDecoder::new(codec, &[]).unwrap();
            let mut shown = 0;
            for index in 0..6u8 {
                let color = [200, 60 + 10 * index, 30, 255];
                let pixels = color.repeat((width * height) as usize);
                let time = i64::from(index) * 100;
                let encoded = encoder
                    .encode(pixels, PixelFormat::Rgba, time, 100, index == 3)
                    .unwrap()
                    .unwrap();
                // An encoder can add others, when the whole picture changes.
                assert!(encoded.is_key_frame || (index != 0 && index != 3), "{codec} {index}");
                decoder.decode(&encoded.data, None, u64::from(index)).unwrap();
                while decoder.next_picture().is_some() {
                    let pixels = decoder.pixels(PixelFormat::Rgba).unwrap();
                    let is_close = color.iter().zip(&pixels).all(|(a, b)| a.abs_diff(*b) <= 6);
                    assert!(is_close, "{codec} {index}: {:?} instead of {color:?}", &pixels[..4]);
                    shown += 1;
                }
            }
            assert_eq!(shown, 6);
            let mut encode =
                |pixels: Vec<u8>, duration| encoder.encode(pixels, PixelFormat::Rgba, 1000, duration, false);
            assert!(encode(vec![0; 4], 100).is_err());
            assert!(encode(vec![0; (4 * width * height) as usize], 0).is_err());
        }
        assert!(PictureEncoder::new(&PictureEncoderOptions::new(codec, 0, 10)).is_err());
        assert!(PictureEncoder::new(&PictureEncoderOptions::new(codec, u32::MAX, u32::MAX)).is_err());
    }
}

/// A tone for this many samples of each of the two channels.
fn tone(len: usize) -> Vec<f32> {
    let sample = |at: usize| (at as f32 * 0.05).sin() * 0.4;
    (0..len).flat_map(|at| [sample(at), -sample(at)]).collect()
}

fn encode_sound(samples: &[f32]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut encoder = SoundEncoder::new(2, None).unwrap();
    let mut packets = Vec::new();
    // Not the length of a packet.
    for part in samples.chunks(2 * 777) {
        packets.extend(encoder.encode(part).unwrap());
    }
    packets.extend(encoder.finish().unwrap());
    (encoder.header(), packets)
}

#[test]
fn live_pictures_follow_the_clock() {
    /// On this computer, everything takes very long.
    fn slow_clock() -> Duration {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        Duration::from_millis(200 * CALLS.fetch_add(1, Ordering::Relaxed))
    }

    const SIDE: u32 = 128;
    let encode = |codec, is_live| {
        let mut options = PictureEncoderOptions::new(codec, SIDE, SIDE);
        options.is_live = is_live;
        let mut encoder = PictureEncoder::with_clock(&options, Some(slow_clock)).unwrap();
        let mut decoder = PictureDecoder::new(codec, &[]).unwrap();
        let mut packets = Vec::new();
        for index in 0..20u32 {
            // A pattern that moves.
            let pixels = (0..SIDE * SIDE).flat_map(|i| {
                let (x, y) = (i % SIDE + 3 * index, i / SIDE + index);
                [(x * y / 8) as u8, (x * 5) as u8, (y * 7) as u8, 255]
            });
            let time = i64::from(index) * 40;
            let picture = encoder.encode(pixels.collect(), PixelFormat::Rgba, time, 40, false);
            if let Some(picture) = picture.unwrap() {
                decoder.decode(&picture.data, None, u64::from(index)).unwrap();
                while decoder.next_picture().is_some() {}
                packets.push(picture.data);
            }
        }
        packets
    };
    // Only VP8 has other speeds.
    assert!(encode(VideoCodec::Vp8, true) != encode(VideoCodec::Vp8, false));
    assert!(encode(VideoCodec::Vp9, true) == encode(VideoCodec::Vp9, false));
}

#[test]
fn encoded_sound_can_be_decoded() {
    let samples = tone(48_000);
    let (header, packets) = encode_sound(&samples);
    let mut decoder = SoundDecoder::new(AudioCodec::Opus, &header, 0).unwrap();
    assert_eq!((decoder.sample_rate(), decoder.channels()), (48_000, 2));
    let mut decoded = Vec::new();
    for (packet, index) in packets.iter().zip(0..) {
        decoded.extend(decoder.decode(packet, index * PACKET_NS, 0).unwrap().samples);
    }
    // All of it is there, at the same place.
    assert!(decoded.len() >= samples.len());
    let error = samples
        .iter()
        .zip(&decoded)
        .skip(2000)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>();
    let noise = (error / samples.len() as f32).sqrt();
    assert!(noise < 0.05, "{noise}");

    let mut encoder = SoundEncoder::new(2, None).unwrap();
    assert!(encoder.encode(&[0.0; 3]).is_err());
    assert!(SoundEncoder::new(3, None).is_err());
}

/// Makes an MP4 with pictures and sound.
fn mp4_with_sound() -> Vec<u8> {
    let (header, packets) = encode_sound(&tone(48_000));
    let mut movie = xmf_mp4::MovieHeader::new(xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264));
    movie.audio = Some(xmf_mp4::AudioTrack::opus(header));
    let mut muxer = xmf_mp4::Muxer::new_seekable(Cursor::new(Vec::new()), movie).unwrap();
    let pictures = recordings::encode(VideoCodec::H264);
    for (index, packet) in (0..).zip(&packets) {
        let time_ns = index * PACKET_NS;
        if let Some(picture) = pictures.iter().find(|picture| picture.time_ns == time_ns) {
            let frame = xmf_mp4::Frame::video(picture.time_ns, picture.is_key_frame, &picture.data);
            muxer.write_frame(frame).unwrap();
        }
        muxer.write_frame(xmf_mp4::Frame::audio(time_ns, packet)).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

/// Returns the first time and the samples of the sound.
fn play_sound(file: Vec<u8>) -> (Option<u64>, Vec<f32>) {
    let mut reader = open(file);
    let index = reader
        .tracks()
        .iter()
        .position(|track| track.kind == TrackKind::Audio)
        .unwrap();
    let track = reader.tracks()[index].clone();
    let mut decoder = SoundDecoder::new(AudioCodec::Opus, &track.codec_private, track.codec_delay_ns).unwrap();
    let (mut start, mut samples) = (None, Vec::new());
    while let Some(frame) = reader.next_frame().unwrap() {
        if frame.track == index {
            let sound = decoder
                .decode(&frame.data, frame.time_ns, frame.discard_padding_ns)
                .unwrap();
            if start.is_none() && !sound.samples.is_empty() {
                start = Some(sound.start_ns);
            }
            samples.extend(sound.samples);
        }
    }
    (start, samples)
}

#[test]
fn mp4_files_of_other_programs_have_the_same_sound() {
    let file = mp4_with_sound();
    // Cadeau does not make HEVC, so this one is read in another way.
    let mut other = file.clone();
    let places: Vec<_> = file
        .windows(4)
        .enumerate()
        .filter(|(_, bytes)| *bytes == b"avc1")
        .map(|(at, _)| at)
        .collect();
    for at in places {
        other[at..at + 4].copy_from_slice(b"hvc1");
    }
    let reader = open(other.clone());
    assert_eq!(reader.container(), "mp4");
    let video = &reader.tracks()[0];
    assert_eq!((video.kind, video.codec.name()), (TrackKind::Video, "hevc"));
    assert_eq!(video.size, (WIDTH, HEIGHT));

    let (start, samples) = play_sound(file);
    let (other_start, other_samples) = play_sound(other);
    assert_eq!(start, Some(0));
    assert_eq!(other_start, start);
    assert!(samples.len() > 2 * 47_000);
    assert_eq!(samples, other_samples);
}

#[test]
fn files_that_are_no_recordings_are_errors() {
    for file in [
        Vec::new(),
        vec![0; 1000],
        b"\0\0\0\x18ftypisom\0\0\0\0isommp42".to_vec(),
    ] {
        assert!(RecordingReader::new(Cursor::new(file)).is_err());
    }
    // The rest of a file that is cut is an error or the end, and not a panic.
    for codec in CODECS {
        let file = recordings::recording(codec);
        for len in (0..file.len()).step_by(97) {
            if let Ok(mut reader) = RecordingReader::new(Cursor::new(&file[..len])) {
                while let Ok(Some(_)) = reader.next_frame() {}
            }
        }
    }
}

mod record {
    use std::io::Cursor;

    use cadeau_wasm::pixels::PixelFormat;
    use cadeau_wasm::{Environment, Recorder, RecorderOptions};
    use xmf_record::Codec;

    use super::*;

    type File = Cursor<Vec<u8>>;

    fn gray(level: u8) -> Vec<u8> {
        vec![level; (WIDTH * HEIGHT * 4) as usize]
    }

    /// Records four pictures, with a sound and an event.
    fn record(codec: Codec, file: Option<File>) -> Vec<u8> {
        let mut options = RecorderOptions::new(codec, WIDTH, HEIGHT);
        options.has_events = true;
        options.set_sound(48_000, 1, None).unwrap();
        options.set_tag("TITLE", "Test").unwrap();
        let mut recorder = Recorder::new(&options, None, None, Environment::default(), file).unwrap();
        let mut stream = Vec::new();
        for (time, level) in (0..).step_by(200).zip([50, 100, 150, 200]) {
            recorder
                .add_picture(gray(level), PixelFormat::Rgba, WIDTH, HEIGHT, time)
                .unwrap();
            recorder.add_sound(&[0.1; 9600], time, time).unwrap();
            stream.extend(recorder.take_output());
        }
        recorder.add_event("window", "Title", 610, 620).unwrap();
        let (file, end) = recorder.finish(800).unwrap();
        stream.extend(end.unwrap_or_default());
        file.map_or(stream, Cursor::into_inner)
    }

    #[test]
    fn recordings_have_their_pictures_sound_and_events() {
        for codec in [Codec::Vp8, Codec::Vp9, Codec::Av1, Codec::H264] {
            for file in [Some(File::default()), None] {
                let mut reader = open(record(codec, file));
                let kinds: Vec<_> = reader.tracks().iter().map(|track| track.kind).collect();
                assert_eq!(kinds.len(), 3, "{codec:?}: {kinds:?}");
                let mut counts = [0; 3];
                while let Some(frame) = reader.next_frame().unwrap() {
                    counts[frame.track] += 1;
                }
                assert!(
                    counts[0] >= 4 && counts[1] >= 39 && counts[2] == 1,
                    "{codec:?}: {counts:?}"
                );
            }
        }
    }

    #[test]
    fn a_recording_without_pictures_is_nothing() {
        let options = RecorderOptions::new(Codec::Vp8, WIDTH, HEIGHT);
        for file in [Some(File::default()), None] {
            let recorder = Recorder::new(&options, None, None, Environment::default(), file).unwrap();
            assert!(matches!(recorder.finish(10), Ok((None, None))));
        }
    }

    #[test]
    fn wrong_settings_and_pictures_are_errors() {
        let new = |options: &RecorderOptions| {
            Recorder::new(options, None, None, Environment::default(), Some(File::default()))
        };
        let options = |codec| RecorderOptions::new(codec, WIDTH, HEIGHT);
        let mut slow = options(Codec::Vp8);
        slow.frame_rate = 0;
        assert!(new(&slow).is_err());
        let mut color = options(Codec::Vp8);
        color.has_full_color = true; // Only VP9 has it.
        assert!(new(&color).is_err());
        assert!(options(Codec::Vp8).set_sound(48_000, 3, None).is_err());
        let mut recorder = new(&options(Codec::Vp8)).unwrap();
        assert!(recorder
            .add_picture(vec![0; 10], PixelFormat::Rgba, WIDTH, HEIGHT, 0)
            .is_err());
        assert!(recorder
            .add_picture(vec![0; 10], PixelFormat::Rgba, u32::MAX, u32::MAX, 0)
            .is_err());
        assert!(recorder.add_sound(&[0.0; 100], 0, 0).is_err());
        assert!(recorder.add_event("window", "Title", 0, 0).is_err());
    }
}

mod write {
    use std::io::Cursor;

    use cadeau_wasm::{FileWriter, FileWriterOptions, SoundTrack, WriterKey};
    use recordings::Packet;
    use xmf_aes::Aes128;
    use xmf_media::{Colors, Container};
    use xmf_webm::Encryption;

    use super::*;

    type File = Cursor<Vec<u8>>;

    const MS: u64 = 1_000_000;
    /// The times do not start at zero.
    const START_NS: u64 = 5_000 * MS;
    const KEY: [u8; 16] = [3; 16];

    /// What the two kinds of files can have.
    const FILES: [(Container, VideoCodec); 7] = [
        (Container::WebM, VideoCodec::Vp8),
        (Container::WebM, VideoCodec::Vp9),
        (Container::WebM, VideoCodec::Av1),
        (Container::Mp4, VideoCodec::Vp8),
        (Container::Mp4, VideoCodec::Vp9),
        (Container::Mp4, VideoCodec::Av1),
        (Container::Mp4, VideoCodec::H264),
    ];

    /// In which order the page gives the pictures and the sound.
    #[derive(Debug, Clone, Copy)]
    enum Order {
        ByTime,
        PicturesFirst,
        SoundFirst,
    }

    fn options(container: Container, codec: VideoCodec) -> FileWriterOptions {
        let mut options = FileWriterOptions::new(container, codec, WIDTH, HEIGHT);
        options.colors = Colors::SCREEN;
        options
    }

    fn with_sound(mut options: FileWriterOptions, header: Vec<u8>) -> FileWriterOptions {
        options.sound = Some(SoundTrack {
            codec: AudioCodec::Opus,
            sample_rate: 48_000,
            channels: 2,
            header,
        });
        options.has_events = true;
        options.tags.push(("TITLE".to_owned(), "Test".to_owned()));
        options
    }

    fn finish(writer: FileWriter<File>, mut stream: Vec<u8>, end_ns: Option<u64>) -> Vec<u8> {
        let (file, rest) = writer.finish(end_ns).unwrap();
        stream.extend(rest);
        file.map_or(stream, Cursor::into_inner)
    }

    fn write(
        options: FileWriterOptions,
        pictures: &[Packet],
        sound: &[Vec<u8>],
        order: Order,
        file: Option<File>,
    ) -> Vec<u8> {
        enum Input<'a> {
            Picture(&'a Packet),
            Sound(&'a [u8]),
        }

        let has_chapters = file.is_some() && options.container == Container::WebM;
        let mut writer = FileWriter::new(options, None, file).unwrap();
        // Too early, thus at the start.
        writer.add_event("window", "First", 10).unwrap();
        // Before the first picture.
        writer.add_sound(sound[0].clone(), START_NS - 20 * MS).unwrap();
        let pictures = pictures
            .iter()
            .map(|picture| (picture.time_ns, Input::Picture(picture)));
        let packets = (0..)
            .zip(sound)
            .map(|(index, packet)| (index * PACKET_NS, Input::Sound(packet)));
        let mut inputs: Vec<_> = pictures.chain(packets).collect();
        match order {
            Order::ByTime => inputs.sort_by_key(|(time_ns, _)| *time_ns),
            Order::PicturesFirst => {}
            Order::SoundFirst => inputs.sort_by_key(|(_, input)| matches!(input, Input::Picture(_))),
        }
        let mut stream = Vec::new();
        for (time_ns, input) in inputs {
            let time_ns = START_NS + time_ns;
            match input {
                Input::Picture(picture) => writer.add_picture(picture.data.clone(), None, time_ns).unwrap(),
                Input::Sound(packet) => writer.add_sound(packet.to_vec(), time_ns).unwrap(),
            }
            stream.extend(writer.take_output());
        }
        writer
            .add_event("window", "Last", START_NS + 60 * PACKET_NS * 100)
            .unwrap();
        if has_chapters {
            writer.add_chapter("Second", START_NS + 500 * MS).unwrap();
            writer.add_chapter("First", START_NS).unwrap();
        }
        finish(writer, stream, None)
    }

    #[test]
    fn files_have_all_that_the_page_gives_in_any_order() {
        let (header, sound) = encode_sound(&tone(48_000));
        for (container, codec) in FILES {
            let pictures = recordings::encode(codec);
            for file in [Some(File::default()), None] {
                let mut files = Vec::new();
                for order in [Order::ByTime, Order::PicturesFirst, Order::SoundFirst] {
                    let options = with_sound(options(container, codec), header.clone());
                    files.push(write(options, &pictures, &sound, order, file.clone()));
                }
                let context = format!("{codec} in {container:?}, file: {}", file.is_some());
                // A stream depends on when things come, and not only on their times.
                if container == Container::WebM || file.is_some() {
                    assert!(files[0] == files[1] && files[0] == files[2], "{context}");
                }
                for bytes in files {
                    let mut reader = open(bytes);
                    let codecs: Vec<_> = reader
                        .tracks()
                        .iter()
                        .map(|track| track.codec.name().to_owned())
                        .collect();
                    assert_eq!(codecs, [video_codec_name(codec), "opus", "events"], "{context}");
                    let has_chapters = container == Container::WebM && file.is_some();
                    let chapters: Vec<_> = reader
                        .chapters()
                        .into_iter()
                        .map(|chapter| (chapter.start_ns, chapter.title))
                        .collect();
                    let expected = [(0, "First".to_owned()), (500 * MS, "Second".to_owned())];
                    let expected: &[_] = if has_chapters { &expected } else { &[] };
                    assert_eq!(chapters, expected, "{context}");

                    let mut found = [Vec::new(), Vec::new(), Vec::new()];
                    while let Some(frame) = reader.next_frame().unwrap() {
                        found[frame.track].push((frame.time_ns, frame.data));
                    }
                    let [found_pictures, found_sound, events] = found;
                    assert_eq!(found_pictures.len(), pictures.len(), "{context}");
                    for (found, picture) in found_pictures.iter().zip(&pictures) {
                        assert!(found.0.abs_diff(picture.time_ns) < MS, "{context}");
                    }
                    assert_eq!(found_sound.len(), sound.len(), "{context}");
                    assert!(found_sound.iter().zip(&sound).all(|(found, packet)| found.1 == *packet));
                    assert_eq!(events.len(), 2, "{context}");
                    assert_eq!(events[0].0, 0, "{context}");
                }
            }
        }
    }

    #[test]
    fn written_pictures_can_be_decoded() {
        for (container, codec) in FILES {
            let pictures = recordings::encode(codec);
            for file in [Some(File::default()), None] {
                let mut writer = FileWriter::new(options(container, codec), None, file).unwrap();
                for picture in &pictures {
                    writer.add_picture(picture.data.clone(), None, picture.time_ns).unwrap();
                }
                let stream = writer.take_output();
                let mut reader = open(finish(writer, stream, None));
                assert_eq!(reader.tracks()[0].size, (WIDTH, HEIGHT));
                assert_levels(&levels(&mut reader, codec), 0..PICTURES);
            }
        }
    }

    #[test]
    fn the_end_gives_the_duration() {
        for (container, codec) in FILES {
            let pictures = recordings::encode(codec);
            let mut writer = FileWriter::new(options(container, codec), None, Some(File::default())).unwrap();
            for picture in &pictures {
                writer.add_picture(picture.data.clone(), None, picture.time_ns).unwrap();
            }
            let end_ns = pictures.last().unwrap().time_ns + 3_000 * MS;
            let reader = open(finish(writer, Vec::new(), Some(end_ns)));
            let duration_ns = reader.duration_ns().unwrap();
            assert!(
                duration_ns.abs_diff(end_ns) <= MS,
                "{codec} in {container:?}: {duration_ns}"
            );
        }
    }

    #[test]
    fn files_can_be_encrypted_or_transparent() {
        let pictures = recordings::encode(VideoCodec::Vp8);
        let key = WriterKey {
            encryption: Encryption::new(b"id".to_vec()),
            cipher: Aes128::new(&KEY),
            first_iv: 7,
        };
        let webm = || options(Container::WebM, VideoCodec::Vp8);
        let mut writer = FileWriter::new(webm(), Some(key), Some(File::default())).unwrap();
        for picture in &pictures {
            writer.add_picture(picture.data.clone(), None, picture.time_ns).unwrap();
        }
        let mut reader = open(finish(writer, Vec::new(), None));
        assert_eq!(reader.tracks()[0].key_id.as_deref(), Some(b"id".as_slice()));
        reader.add_cipher(b"id", Aes128::new(&KEY));
        assert_eq!(reader.next_frame().unwrap().unwrap().data, pictures[0].data);

        let mut options = webm();
        options.has_alpha = true;
        let mut writer = FileWriter::new(options, None, Some(File::default())).unwrap();
        for picture in &pictures {
            let alpha = Some(picture.data.clone());
            writer
                .add_picture(picture.data.clone(), alpha, picture.time_ns)
                .unwrap();
        }
        let mut reader = open(finish(writer, Vec::new(), None));
        assert!(reader.tracks()[0].has_alpha);
        let first = reader.next_frame().unwrap().unwrap();
        assert_eq!(first.alpha.as_deref(), Some(pictures[0].data.as_slice()));
    }

    #[test]
    fn times_can_repeat_but_not_go_back() {
        let (header, sound) = encode_sound(&tone(4_800));
        let pictures = recordings::encode(VideoCodec::Vp8);
        for container in [Container::WebM, Container::Mp4] {
            let options = with_sound(options(container, VideoCodec::Vp8), header.clone());
            let mut writer = FileWriter::new(options, None, Some(File::default())).unwrap();
            let start = 1_000 * MS;
            writer.add_picture(pictures[0].data.clone(), None, start).unwrap();
            writer.add_sound(sound[0].clone(), start).unwrap();
            writer.add_picture(pictures[1].data.clone(), None, start).unwrap();
            writer.add_sound(sound[1].clone(), start).unwrap();
            assert!(writer.add_picture(pictures[2].data.clone(), None, start - 1).is_err());
            assert!(writer.add_sound(sound[2].clone(), start - 1).is_err());
            // What was refused is not in the file, and the writer still works.
            writer
                .add_picture(pictures[2].data.clone(), None, start + 40 * MS)
                .unwrap();
            let mut reader = open(finish(writer, Vec::new(), None));
            let (mut count, mut last) = ([0; 2], [0; 2]);
            while let Some(frame) = reader.next_frame().unwrap() {
                assert!(frame.time_ns >= last[frame.track]);
                last[frame.track] = frame.time_ns;
                count[frame.track] += 1;
            }
            assert_eq!(count, [3, 2], "{container:?}");
            assert_eq!(last[0], 40 * MS, "{container:?}");
        }
    }

    #[test]
    fn a_sound_that_stops_does_not_stop_the_file() {
        let (header, sound) = encode_sound(&tone(4_800));
        let pictures = recordings::encode(VideoCodec::Vp8);
        let options = with_sound(options(Container::WebM, VideoCodec::Vp8), header);
        let mut writer: FileWriter<File> = FileWriter::new(options, None, None).unwrap();
        writer.add_sound(sound[0].clone(), 0).unwrap();
        // The first picture is at the same time as the sound, and the second one waits for it.
        writer.add_picture(pictures[0].data.clone(), None, 0).unwrap();
        assert!(!writer.take_output().is_empty());
        writer.add_picture(pictures[1].data.clone(), None, 1_000 * MS).unwrap();
        assert!(writer.take_output().is_empty());
        writer.add_picture(pictures[2].data.clone(), None, 11_001 * MS).unwrap();
        assert!(!writer.take_output().is_empty());
        // This is now too late.
        assert!(writer.add_sound(sound[1].clone(), 20 * MS).is_err());
        // The writer still works.
        writer.add_sound(sound[2].clone(), 11_000 * MS).unwrap();
        writer.finish(None).unwrap();
    }

    #[test]
    fn wrong_settings_and_frames_are_errors() {
        let new = |options| FileWriter::new(options, None, Some(File::default()));
        assert!(new(options(Container::WebM, VideoCodec::H264)).is_err());
        let mut alpha = options(Container::Mp4, VideoCodec::Vp9);
        alpha.has_alpha = true;
        assert!(new(alpha).is_err());
        let mut empty = options(Container::WebM, VideoCodec::Vp8);
        empty.width = 0;
        assert!(new(empty).is_err());
        let mut vorbis = with_sound(options(Container::Mp4, VideoCodec::H264), vec![1]);
        vorbis.sound.as_mut().unwrap().codec = AudioCodec::Vorbis;
        assert!(new(vorbis).is_err());
        assert!(new(with_sound(options(Container::WebM, VideoCodec::Vp8), Vec::new())).is_err());

        let pictures = recordings::encode(VideoCodec::Vp8);
        // The header of the sound is only read with the first picture.
        let mut writer = new(with_sound(options(Container::WebM, VideoCodec::Vp8), vec![1, 2, 3])).unwrap();
        assert!(writer.add_picture(pictures[0].data.clone(), None, 0).is_err());
        assert!(writer.add_picture(pictures[1].data.clone(), None, 1).is_err());
        assert!(writer.finish(None).is_err());

        let mut writer = new(options(Container::WebM, VideoCodec::Vp8)).unwrap();
        let mut add = |index: usize, time_ns| writer.add_picture(pictures[index].data.clone(), None, time_ns);
        assert!(add(1, 0).is_err()); // It is not a key frame.
        add(0, 10 * MS).unwrap();
        assert!(add(1, 9 * MS).is_err());
        add(1, 20 * MS).unwrap();
        assert!(writer.add_picture(Vec::new(), None, 30 * MS).is_err());
        assert!(writer.add_picture(vec![1], Some(vec![1]), 30 * MS).is_err());
        assert!(writer.add_sound(vec![1], 30 * MS).is_err());
        assert!(writer.add_event("window", "Title", 30 * MS).is_err());
        writer.finish(None).unwrap();

        let writer = new(options(Container::Mp4, VideoCodec::H264)).unwrap();
        assert!(writer.finish(None).is_err());
        let mut live: FileWriter<File> =
            FileWriter::new(options(Container::WebM, VideoCodec::Vp8), None, None).unwrap();
        assert!(live.add_chapter("Title", 0).is_err());
    }
}
