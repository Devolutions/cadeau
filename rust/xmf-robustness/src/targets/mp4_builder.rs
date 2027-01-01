//! What makes MP4 files from packets.

use std::io::Cursor;

use xmf_mp4::file::{
    AudioSettings, CodecName, Cue, CueDecoder, Layout, MediaKind, MovieBuilder, NewPacket, NewTrack, PcmFormat, Reader,
    TrackFormat, VideoSettings,
};
use xmf_mp4::Dimensions;

use crate::input::{Input, Packets};

/// The codecs, by the byte that chooses them.
pub(crate) const CODECS: [CodecName; 24] = [
    CodecName::H264,
    CodecName::Hevc,
    CodecName::Vvc,
    CodecName::Av1,
    CodecName::Vp8,
    CodecName::Vp9,
    CodecName::Mpeg2Video,
    CodecName::ProRes,
    CodecName::Aac,
    CodecName::Mp3,
    CodecName::Ac3,
    CodecName::Eac3,
    CodecName::TrueHd,
    CodecName::Dts,
    CodecName::Flac,
    CodecName::Alac,
    CodecName::Opus,
    CodecName::Vorbis,
    CodecName::Pcm(PcmFormat::new_integer(16, false)),
    CodecName::Pcm(PcmFormat::new_integer(24, true)),
    CodecName::Pcm(PcmFormat::new_float(32, false)),
    CodecName::TimedText,
    CodecName::WebVtt,
    CodecName::Ttml,
];

/// A track, with what its packets must be in the file.
#[derive(Debug)]
struct Expected {
    position: usize,
    kind: MediaKind,
    time: i64,
    packets: Vec<(i64, bool, Vec<u8>)>,
}

/// Returns a track of a movie, from six bytes and a configuration.
fn track(input: &mut Input<'_>) -> NewTrack {
    let codec = CODECS[usize::from(input.byte()) % CODECS.len()];
    let (flags, a, b) = (input.byte(), input.u16(), input.u16());
    let len = input.byte();
    let config = Some(input.take(len.into()).to_vec()).filter(|config| !config.is_empty());
    let format = match codec {
        CodecName::TimedText | CodecName::WebVtt | CodecName::Ttml => TrackFormat::text(codec, config),
        CodecName::H264
        | CodecName::Hevc
        | CodecName::Vvc
        | CodecName::Av1
        | CodecName::Vp8
        | CodecName::Vp9
        | CodecName::Mpeg2Video
        | CodecName::ProRes => {
            let mut settings = VideoSettings::new(Dimensions::new(a.into(), b.into()));
            settings.pixel_aspect_ratio = (flags & 4 != 0).then_some((a.into(), b.into()));
            TrackFormat::video(codec, config, settings)
        }
        _ => TrackFormat::audio(codec, config, AudioSettings::new((a % 31).into(), f64::from(b) * 4.0)),
    };
    // With larger time scales, the start of a track is rounded.
    let mut track = NewTrack::new(format, 1 << (flags >> 3).min(23));
    track.rotation = u32::from(flags & 3) * 90;
    track
}

/// Makes a movie from the input, writes it, and reads it.
pub(crate) fn mp4_builder(whole: &[u8]) {
    let mut input = Input(whole);
    let choice = input.byte();
    let mut builder = MovieBuilder::new();
    let mut tracks = Vec::new();
    for _ in 0..=choice & 3 {
        let track = track(&mut input);
        let kind = track.format.kind();
        if let Ok(position) = builder.add_track(track) {
            tracks.push(Expected {
                position,
                kind,
                time: 0,
                packets: Vec::new(),
            });
        }
    }
    if tracks.is_empty() {
        return;
    }
    for (kind, packet) in Packets(input) {
        let position = usize::from(kind & 3) % tracks.len();
        let track = &mut tracks[position];
        let mut packet = Input(packet);
        // Mostly forward, with some steps back.
        let step = i64::from(i16::from_le_bytes([packet.byte(), packet.byte()]));
        let duration = packet.u16();
        if track.kind == MediaKind::Text {
            let mut cue = Cue::default();
            (cue.start, cue.end) = (track.time, track.time + i64::from(duration));
            cue.text = String::from_utf8_lossy(packet.0).into_owned();
            let _ = builder.push_cue(track.position, cue);
        } else {
            let mut new = NewPacket::new(track.time, packet.0).with_keyframe(kind & 16 != 0);
            if kind & 8 != 0 {
                let (start, len) = (usize::from(packet.u16()), usize::from(packet.u16()));
                if let Some(data) = whole.get(start..start + len) {
                    (new.position, new.data) = (Some(start as u64), data);
                } else if start % 16 == 0 {
                    // There is nothing there, so there is no movie.
                    new.position = Some(whole.len() as u64);
                }
            }
            new.duration = (kind & 32 != 0).then_some(duration.into());
            if builder.push(track.position, &new).is_ok() {
                track.packets.push((track.time, new.is_keyframe, new.data.to_vec()));
            }
        }
        // Some are very far away.
        track.time = track.time.saturating_add(step << if kind & 4 == 0 { 0 } else { 32 });
    }
    if choice & 4 != 0 {
        let _ = builder.set_end(tracks[0].position, tracks[0].time);
    }
    let Ok(mut movie) = builder.finish(Cursor::new(whole)) else {
        return;
    };
    let layout = match choice >> 3 & 3 {
        0 => Layout::IndexFirst,
        1 => Layout::IndexLast,
        _ => Layout::Fragments {
            min_duration_ns: 1 << (choice >> 4),
        },
    };
    let Ok(file) = movie.write(Vec::new(), layout) else {
        return;
    };
    let mut reader = Reader::new(Cursor::new(&file[..])).expect("the file is valid");
    tracks.retain(|track| track.kind == MediaKind::Text || !track.packets.is_empty());
    assert_eq!(reader.tracks().len(), tracks.len(), "tracks are missing");
    check(&mut reader, &tracks);
}

/// Checks that the file has what was given.
fn check(reader: &mut Reader<Cursor<&[u8]>>, tracks: &[Expected]) {
    // The reader gives several instants of sound without compression at once.
    let is_pcm = |track: &xmf_mp4::file::Track| track.entries.iter().any(|entry| entry.pcm_format().is_some());
    let is_pcm: Vec<bool> = reader.tracks().iter().map(is_pcm).collect();
    let mut texts: Vec<_> = reader
        .tracks()
        .iter()
        .map(|track| CueDecoder::new(track.entries[0].codec()))
        .collect();
    let mut counts = vec![0; tracks.len()];
    while let Some(packet) = reader.next_packet().expect("the packets are in the file") {
        if let Some(decoder) = &mut texts[packet.track] {
            let start = packet.presentation_time;
            decoder.push(start, start + i64::from(packet.duration), packet.data);
            continue;
        }
        let count = &mut counts[packet.track];
        if !is_pcm[packet.track] {
            let (time, is_keyframe, data) = &tracks[packet.track].packets[*count];
            assert_eq!(
                packet.presentation_time, *time,
                "packet {count} of track {}",
                packet.track
            );
            assert_eq!(
                packet.is_keyframe, *is_keyframe,
                "packet {count} of track {}",
                packet.track
            );
            assert_eq!(packet.data, data, "packet {count} of track {}", packet.track);
        }
        *count += 1;
    }
    for (track, count) in tracks.iter().zip(counts) {
        assert!(count >= track.packets.len(), "packets are missing");
    }
}
