//! Reads and decodes, and encodes with all the codecs.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used, clippy::similar_names)]
#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]

#[allow(dead_code)] // Only a part of it is needed here.
#[path = "../../xmf-media/tests/recordings/mod.rs"]
mod recordings;

use std::io::Cursor;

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
