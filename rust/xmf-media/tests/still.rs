//! Finds the parts of recordings where nothing happens.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]

#[allow(dead_code)] // Only a part of it is needed here.
mod recordings;

use std::io::Cursor;

use recordings::{codecs, Packet, TempFile, KEY_FRAMES, PICTURES, STEP_NS};
use xmf_media::{RewriteError, Silence, StillFinder, StillPart, StillParts, VideoCodec, VideoDecoder};
use xmf_opus::{Application, Channels, Encoder, SampleRate, MAX_PACKET_BYTES};
use xmf_webm::{CodecId, Frame, Muxer, SegmentHeader, TextCue, TextKind, Track};

/// The pictures change until this one,
const FIRST: u8 = 4;
/// and again from this one.
const LAST: u8 = 17;

/// Encodes pictures that are the same between [`FIRST`] and [`LAST`].
fn encode(codec: VideoCodec) -> Vec<Packet> {
    recordings::encode_with(codec, |index, _, _| {
        recordings::level(if (FIRST..LAST).contains(&index) { FIRST } else { index })
    })
}

fn time(index: u8) -> u64 {
    u64::from(index) * STEP_NS
}

fn find(name: &str, file: &[u8]) -> StillParts {
    let file = TempFile::with(&format!("still-{name}"), file);
    StillFinder::new().with_min_ns(time(3)).find(&file.0).unwrap()
}

fn times(parts: &[StillPart]) -> Vec<(u64, u64)> {
    parts.iter().map(|part| (part.start_ns, part.end_ns)).collect()
}

#[test]
fn a_part_is_between_two_changes() {
    for codec in codecs() {
        let packets = encode(codec);
        let parts = find(&codec.to_string(), &recordings::recording_of(codec, &packets));
        assert_eq!(times(&parts.still), [(time(FIRST), time(LAST))], "{codec}");
        assert_eq!(parts.unknown, [], "{codec}");

        // All the pictures change.
        let parts = find(&codec.to_string(), &recordings::recording(codec));
        assert_eq!(parts, StillParts::default(), "{codec}");
    }
}

#[test]
fn a_small_change_is_found() {
    // A square of 8x8 pixels, as small as a letter, is there from this picture.
    let change = 9;
    for codec in codecs() {
        let packets = recordings::encode_with(codec, |index, x, y| {
            let is_letter = index >= change && (72..80).contains(&x) && (40..48).contains(&y);
            if is_letter {
                160
            } else {
                90
            }
        });
        let parts = find(&format!("small-{codec}"), &recordings::recording_of(codec, &packets));
        let expected = [(0, time(change)), (time(change), time(PICTURES - 1))];
        assert_eq!(times(&parts.still), expected, "{codec}");
    }
}

#[test]
fn damaged_pictures_are_not_still() {
    // Not a key frame, and it does not change anything.
    let damaged = 8;
    let next_key = 10;
    assert!(damaged % KEY_FRAMES != 0 && next_key % KEY_FRAMES == 0);
    for codec in codecs() {
        let mut packets = encode(codec);
        packets[usize::from(damaged)].data = if codec == VideoCodec::H264 {
            // A slice without anything in it.
            vec![0, 0, 0, 1, 0x41]
        } else {
            vec![0xFF]
        };
        let parts = find(&format!("picture-{codec}"), &recordings::recording_of(codec, &packets));
        assert_eq!(times(&parts.unknown), [(time(damaged), time(next_key))], "{codec}");
        let expected = [(time(FIRST), time(damaged)), (time(next_key), time(LAST))];
        assert_eq!(times(&parts.still), expected, "{codec}");
    }
}

#[test]
fn incomplete_key_frames_are_not_still() {
    let (damaged, next_key) = (10, 15);
    let mut packets = encode(VideoCodec::Vp8);
    let data = &mut packets[usize::from(damaged)].data;
    // Without most of its data. A decoder that has other pictures accepts this.
    data.truncate(20);
    let first_partition_len = (data.len() as u32 - 10 - 4) << 5;
    let tag = first_partition_len | u32::from(data[0] & 0x1F);
    data[..3].copy_from_slice(&tag.to_le_bytes()[..3]);
    let mut decoder = VideoDecoder::new(VideoCodec::Vp8, 1);
    decoder.decode(&packets[0].data, 0).unwrap();
    decoder.decode(&packets[usize::from(damaged)].data, 0).unwrap();

    let parts = find("incomplete", &recordings::recording_of(VideoCodec::Vp8, &packets));
    assert_eq!(times(&parts.unknown), [(time(damaged), time(next_key))]);
    assert_eq!(times(&parts.still), [(time(FIRST), time(damaged))]);
}

#[test]
fn lost_pictures_are_not_still() {
    const CLUSTER: [u8; 4] = [0x1F, 0x43, 0xB6, 0x75];

    let file = recordings::recording_of(VideoCodec::Vp8, &encode(VideoCodec::Vp8));
    let clusters: Vec<_> = (0..file.len())
        .filter(|at| file[*at..].starts_with(&CLUSTER))
        .skip(1) // The first one is in the index of the elements.
        .collect();
    assert!(clusters.len() > 2);
    // Something happens in the parts that are lost, but the file does not tell it anymore.
    for (index, start) in clusters.iter().enumerate() {
        let end = clusters.get(index + 1).copied().unwrap_or(file.len());
        let mut damaged = file.clone();
        // After the ID, the size and the time.
        damaged[start + 20..end.min(start + 60)].fill(0xFF);
        let parts = find("lost", &damaged);
        assert!(!parts.unknown.is_empty(), "cluster {index}");
        for still in &parts.still {
            let is_apart = |unknown: &StillPart| unknown.end_ns <= still.start_ns || unknown.start_ns >= still.end_ns;
            assert!(parts.unknown.iter().all(is_apart), "cluster {index}: {parts:?}");
        }
    }
}

#[test]
fn nothing_is_still_after_the_end_of_a_file_that_was_cut_short() {
    let file = recordings::recording_of(VideoCodec::Vp8, &encode(VideoCodec::Vp8));
    let truth = (time(FIRST), time(LAST));
    let mut last_ends = 0;
    for len in (0..file.len()).step_by(97) {
        let file = TempFile::with("still-short", &file[..len]);
        let Ok(parts) = StillFinder::new().with_min_ns(time(3)).find(&file.0) else {
            // There is no header yet.
            assert_eq!(last_ends, 0);
            continue;
        };
        let end_ns = parts.still.last().map_or(0, |part| part.end_ns);
        assert!(parts.still.len() <= 1 && end_ns <= truth.1, "{len}: {parts:?}");
        assert!(end_ns >= last_ends, "{len}: {parts:?}");
        last_ends = end_ns;
    }
    assert_eq!(last_ends, truth.1);
}

/// Encodes packets of 20 ms of a tone or of silence.
fn sound(amplitude: impl Fn(u64) -> f64, count: u64) -> Vec<Vec<u8>> {
    const LEN: u64 = 960;
    let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Audio);
    let packets = (0..count).map(|index| {
        let sample = |at| f64::sin((index * LEN + at) as f64 * 0.06) * amplitude(index);
        let samples: Vec<i16> = (0..LEN).map(|at| sample(at) as i16).collect();
        let mut packet = vec![0; MAX_PACKET_BYTES];
        let len = encoder.encode(&samples, &mut packet).unwrap();
        packet.truncate(len);
        packet
    });
    packets.collect()
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn sound_and_events_are_not_still() {
    const PACKET_NS: u64 = 20_000_000;
    // Between the packets of the first picture that stays and of the next change.
    let (sound_start, sound_end) = (time(8), time(9));
    let event = time(13);

    let video = encode(VideoCodec::Vp8);
    let (mut header, video_track): (SegmentHeader, _) = recordings::webm_header(VideoCodec::Vp8, &video[0].data);
    let audio_track = header.add_track(Track::audio(CodecId::Opus, 48_000.0, 1)).unwrap();
    let event_track = header.add_track(Track::text(TextKind::Metadata)).unwrap();
    let amplitude = |index| {
        if (sound_start..sound_end).contains(&(index * PACKET_NS)) {
            16.0
        } else {
            0.0
        }
    };
    let audio = sound(amplitude, time(PICTURES) / PACKET_NS);

    let mut frames: Vec<_> = video
        .iter()
        .map(|packet| recordings::frame(video_track, packet))
        .collect();
    frames.extend(audio.iter().enumerate().map(|(index, data)| Frame {
        track: audio_track,
        timestamp_ns: index as u64 * PACKET_NS,
        is_keyframe: true,
        discard_padding_ns: None,
        data,
    }));
    frames.sort_by_key(|frame| frame.timestamp_ns);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    let mut cue = TextCue::new("text");
    cue.identifier = "window";
    let mut cue = Some(cue);
    for frame in frames {
        if let Some(cue) = cue.take_if(|_| frame.timestamp_ns > event) {
            muxer.write_text(event_track, event, None, &cue).unwrap();
        }
        muxer.write_frame(frame).unwrap();
    }
    let file = TempFile::with("still-sound", &muxer.finalize().unwrap().into_inner());

    let finder = StillFinder::new().with_min_ns(time(3));
    let parts = finder.find(&file.0).unwrap();
    assert_eq!(parts.unknown, []);
    let still = times(&parts.still);
    let [before, between, after] = still[..] else {
        panic!("{still:?}");
    };
    assert_eq!(before.0, time(FIRST));
    // The encoder starts a sound a bit before, and it fades out.
    assert!(
        (sound_start - 2 * PACKET_NS..=sound_start).contains(&before.1),
        "{still:?}"
    );
    assert!((sound_end..sound_end + time(1)).contains(&between.0), "{still:?}");
    assert_eq!(between.1, event);
    assert_eq!(after, (event, time(LAST)));

    // The sound is below -60 dB.
    let parts = finder.with_silence(Silence::Quiet).find(&file.0).unwrap();
    assert_eq!(times(&parts.still), [(time(FIRST), event), (event, time(LAST))]);

    let parts = finder.with_min_ns(time(LAST)).find(&file.0).unwrap();
    assert_eq!(parts.still, []);
}

#[test]
fn files_without_known_pictures_are_refused() {
    let mut header = SegmentHeader::new("test");
    let track = header.add_track(Track::audio(CodecId::Opus, 48_000.0, 1)).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    let data = sound(|_| 0.0, 1).remove(0);
    let frame = Frame {
        track,
        timestamp_ns: 0,
        is_keyframe: true,
        discard_padding_ns: None,
        data: &data,
    };
    muxer.write_frame(frame).unwrap();
    let file = TempFile::with("still-none", &muxer.finalize().unwrap().into_inner());
    let error = StillFinder::new().find(&file.0).unwrap_err();
    assert!(matches!(error, RewriteError::Input(_)), "{error:?}");
}
