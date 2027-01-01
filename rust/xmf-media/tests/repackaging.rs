//! Copies files from Matroska to MP4 and back, without decoding.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::cast_sign_loss)]

#[allow(dead_code)] // The other tests use the rest.
mod recordings;

use std::fs;
use std::io::Cursor;
use std::num::NonZeroU32;
use std::path::Path;

use recordings::TempFile;
use xmf_media::{
    matroska_to_movie, movie_to_matroska, repackage_file, LeftOut, LeftOutReason, MatroskaOptions, RepackageError,
    RepackageFormat,
};
use xmf_mp4::file::{
    CodecName, Cover, CoverFormat, CueDecoder, Layout, MediaKind, MovieBuilder, NewPacket, NewTrack, StereoLayout,
    TrackFormat, TrackRole,
};
use xmf_webm::{
    Chapter, Chromaticity, CodecId, Colour, Cropping, Dimensions, Frame, MasteringMetadata, Muxer, Packet,
    SegmentHeader, StereoMode, Tag, TextKind, Track, TrackKind, UnsupportedTracks, ZlibDecoder,
};

/// Settings of H.264 with a set of parameters that is too short, which nothing reads here.
const AVCC: &[u8] = &[1, 66, 0, 30, 0xFF, 0xE1, 0, 1, 0x67, 0];
/// Stereo at 48 kHz.
const AAC: &[u8] = &[0x11, 0x90];
/// `OpusHead` for two channels, with 312 samples to drop at the start.
const OPUS_HEAD: &[u8; 19] = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;

struct NoZlib;

impl ZlibDecoder for NoZlib {
    fn decompress(&self, _: &[u8], _: usize) -> Option<Vec<u8>> {
        None
    }
}

/// Packet of a Matroska file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Block {
    /// Index of the track.
    track: usize,
    time_ns: u64,
    duration_ns: Option<u64>,
    is_keyframe: bool,
    discard_ns: Option<i64>,
    data: Vec<u8>,
}

fn block(track: usize, time_ns: u64, is_keyframe: bool, data: &[u8]) -> Block {
    Block {
        track,
        time_ns,
        is_keyframe,
        data: data.to_vec(),
        ..Block::default()
    }
}

fn to_file(header: SegmentHeader, blocks: &[Block]) -> Vec<u8> {
    let numbers: Vec<_> = (0..header.tracks.len())
        .map(|track| header.track_number(track).unwrap())
        .collect();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for block in blocks {
        let mut packet = Packet::new(Frame {
            track: numbers[block.track],
            timestamp_ns: block.time_ns,
            is_keyframe: block.is_keyframe,
            discard_padding_ns: block.discard_ns,
            data: &block.data,
        });
        packet.duration_ns = block.duration_ns;
        muxer.write_packet(packet).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

fn read_blocks(file: &[u8]) -> Vec<Block> {
    let mut reader = xmf_webm::Reader::new_matroska(Cursor::new(file)).unwrap();
    let mut blocks = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        blocks.push(Block {
            track: usize::from(frame.track.get()) - 1,
            time_ns: frame.timestamp_ns,
            duration_ns: packet.duration_ns,
            is_keyframe: frame.is_keyframe,
            discard_ns: frame.discard_padding_ns,
            data: frame.data.to_vec(),
        });
    }
    blocks.sort_by_key(|block| block.track);
    blocks
}

fn to_mp4(file: &[u8], unsupported: UnsupportedTracks) -> Result<(Vec<u8>, Vec<LeftOut>), RepackageError> {
    let mut reader = xmf_webm::Reader::new_matroska(Cursor::new(file)).unwrap();
    let (mut movie, left_out) = matroska_to_movie(&mut reader, Cursor::new(file), unsupported)?;
    Ok((movie.write(Vec::new(), Layout::IndexFirst).unwrap(), left_out))
}

fn to_matroska(file: &[u8], is_webm: bool) -> Result<(Vec<u8>, Vec<LeftOut>), RepackageError> {
    let mut reader = xmf_mp4::file::Reader::new(Cursor::new(file)).unwrap();
    let mut options = MatroskaOptions::default();
    options.is_webm = is_webm;
    let (copy, left_out) = movie_to_matroska(&mut reader, Cursor::new(Vec::new()), options)?;
    Ok((copy.into_inner(), left_out))
}

/// Time of a picture at this rate, rounded as in most files.
fn rounded(index: u64, rate: (u64, u64)) -> u64 {
    (index * rate.1 * 1000 + rate.0 / 2) / rate.0 * MS
}

/// Presentation time and duration in units of the track, whether it is hidden, and data.
type Mp4Packet = (i64, u32, bool, Vec<u8>);

fn mp4_packets(file: &[u8], track: usize) -> Vec<Mp4Packet> {
    let mut reader = xmf_mp4::file::Reader::new(Cursor::new(file)).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_packet().unwrap() {
        if packet.track == track {
            packets.push((
                packet.presentation_time,
                packet.duration,
                packet.is_hidden,
                packet.data.to_vec(),
            ));
        }
    }
    packets
}

#[test]
fn rounded_times_become_exact() {
    let mut header = SegmentHeader::new("test");
    header.is_matroska = true;
    let mut video = Track::video(CodecId::from(b"V_MPEG4/ISO/AVC".to_vec()), Dimensions::new(64, 48));
    video.codec_private = Some(AVCC.to_vec());
    header.add_track(video).unwrap();
    let mut sound = Track::audio(CodecId::from(b"A_AAC".to_vec()), 48_000.0, 2);
    sound.codec_private = Some(AAC.to_vec());
    header.add_track(sound).unwrap();

    // The pictures are decoded in another order.
    const RATE: (u64, u64) = (30_000, 1001);
    let order = [0u64, 2, 1, 4, 3, 5];
    let pictures = order.map(|index| block(0, rounded(index, RATE), index == 0, &[0, 0, 0, 1, index as u8]));
    let sounds = (0..8).map(|index| block(1, rounded(index * 1024, (48_000, 1)), true, &[index as u8; 9]));
    let blocks: Vec<_> = pictures.into_iter().chain(sounds).collect();
    let file = to_file(header, &blocks);

    let (copy, left_out) = to_mp4(&file, UnsupportedTracks::Refuse).unwrap();
    assert_eq!(left_out, []);
    let reader = xmf_mp4::file::Reader::new(Cursor::new(&copy)).unwrap();
    let timescale = reader.tracks()[0].timescale;
    let step = timescale * 1001 / 30_000;
    assert_eq!(timescale % 30_000, 0);
    let expected = order.map(|index| {
        let time = index as i64 * i64::from(step);
        (time, step, false, vec![0, 0, 0, 1, index as u8])
    });
    assert_eq!(mp4_packets(&copy, 0), expected);
    assert_eq!(reader.tracks()[1].timescale, 48_000);
    let expected: Vec<_> = (0..8)
        .map(|index| (index * 1024, 1024, false, vec![index as u8; 9]))
        .collect();
    assert_eq!(mp4_packets(&copy, 1), expected);

    let (back, left_out) = to_matroska(&copy, false).unwrap();
    assert_eq!(left_out, []);
    let without_durations = |mut blocks: Vec<Block>| {
        blocks.iter_mut().for_each(|block| block.duration_ns = None);
        blocks
    };
    assert_eq!(
        without_durations(read_blocks(&back)),
        without_durations(read_blocks(&file))
    );
    let reader = xmf_webm::Reader::new_matroska(Cursor::new(&back)).unwrap();
    assert_eq!(reader.header().tracks[0].codec_private.as_deref(), Some(AVCC));
    assert_eq!(reader.header().tracks[1].codec_private.as_deref(), Some(AAC));

    // H.264 cannot be in a WebM file.
    let Err(RepackageError::Unsupported(left_out)) = to_matroska(&copy, true) else {
        panic!("H.264 is accepted");
    };
    assert_eq!(left_out.len(), 2);
}

#[test]
fn recordings_keep_their_sound_and_events() {
    let mut header = SegmentHeader::new("test");
    header.title = Some(b"A title".to_vec());
    header.date_utc_ns = Some(5 * SECOND as i64);
    header.tags = vec![Tag::new("ARTIST", "Somebody")];
    header.chapters = vec![Chapter::new(0, "One"), Chapter::new(500 * MS, "Two")];
    let mut video = Track::video(CodecId::Vp8, Dimensions::new(64, 48));
    video.language = Some(b"fre".to_vec());
    header.add_track(video).unwrap();
    let mut sound = Track::audio(CodecId::Opus, 48_000.0, 2);
    sound.codec_private = Some(OPUS_HEAD.to_vec());
    sound.codec_delay_ns = 6_500_000;
    sound.seek_pre_roll_ns = 80 * MS;
    sound.name = Some(b"Microphone".to_vec());
    header.add_track(sound).unwrap();
    header.add_track(Track::text(TextKind::Metadata)).unwrap();
    header.add_track(Track::text(TextKind::Subtitles)).unwrap();

    let key = [0x10, 2, 0, 0x9D, 1, 0x2A, 64, 0, 48, 0, 0, 0];
    // The last picture stays until the end.
    let mut blocks = vec![
        block(0, 0, true, &key),
        block(0, 70 * MS, false, &[0x11, 2, 0, 1]),
        block(0, 400 * MS, false, &[0x11, 2, 0, 2]),
    ];
    for index in 0..50 {
        let mut block = block(1, index * 20 * MS, true, &[0xFC, index as u8]);
        block.discard_ns = (index == 49).then_some(10 * MS as i64);
        blocks.push(block);
    }
    for (time, kind, text) in [(100, "window", "Notepad"), (300, "command", "dir\n\nmore")] {
        let cue = [kind, "\n\n", text].concat().into_bytes();
        let mut block = block(2, time * MS, true, &cue);
        block.duration_ns = Some(SECOND);
        blocks.push(block);
    }
    let mut subtitle = block(3, 200 * MS, true, b"7\nline:0\na <b>b</b> &amp; c");
    subtitle.duration_ns = Some(300 * MS);
    blocks.push(subtitle);
    blocks.sort_by_key(|block| block.time_ns);
    let file = to_file(header, &blocks);

    let (copy, left_out) = to_mp4(&file, UnsupportedTracks::Refuse).unwrap();
    assert_eq!(left_out, []);
    let mut reader = xmf_mp4::file::Reader::new(Cursor::new(&copy)).unwrap();
    let kinds: Vec<_> = reader.tracks().iter().map(|track| track.kind).collect();
    assert_eq!(kinds[..3], [MediaKind::Video, MediaKind::Audio, MediaKind::Text]);
    let tracks = reader.tracks();
    assert_eq!(tracks[0].language.as_deref(), Some("fra"));
    assert_eq!(tracks[1].name.as_deref(), Some("Microphone"));
    assert_eq!(tracks[2].handler_name, "Events");
    assert_eq!(reader.info().created, Some(978_307_205));
    let chapters: Vec<_> = reader.read_chapters().unwrap();
    let chapters: Vec<_> = chapters
        .iter()
        .map(|chapter| (chapter.start_ns, chapter.title.as_str()))
        .collect();
    assert_eq!(chapters, [(0, "One"), (500 * MS, "Two")]);
    let tag = |name: &str| {
        let tag = reader.tags().iter().find(|tag| tag.0 == name);
        tag.map(|tag| tag.1.clone())
    };
    assert_eq!(tag("TITLE").as_deref(), Some("A title"));
    assert_eq!(tag("ARTIST").as_deref(), Some("Somebody"));
    // The sound that the decoder drops is before the start, and the end is where the samples that count end.
    let sound = mp4_packets(&copy, 1);
    assert_eq!(sound.len(), 50);
    assert_eq!((sound[0].0, sound[0].1), (-312, 960));
    assert_eq!(reader.end_ns(1).unwrap(), 983_500_000);
    let reader = xmf_mp4::file::Reader::new(Cursor::new(&copy)).unwrap();
    assert!(reader.end_ns(0).unwrap() >= 980_000_000, "{:?}", reader.end_ns(0));
    let mut decoder = CueDecoder::new(CodecName::WebVtt).unwrap();
    let mut cues = Vec::new();
    for (start, duration, _, data) in mp4_packets(&copy, 3) {
        cues.extend(decoder.push(start, start + i64::from(duration), &data));
    }
    cues.extend(decoder.finish());
    let cue = (cues[0].id.as_str(), cues[0].settings.as_str(), cues[0].text.as_str());
    assert_eq!(cue, ("7", "line:0", "a <b>b</b> &amp; c"));

    let (back, left_out) = to_matroska(&copy, true).unwrap();
    assert_eq!(left_out, []);
    let (before, after) = (read_blocks(&file), read_blocks(&back));
    assert_eq!(after.len(), before.len());
    for (before, after) in before.iter().zip(&after) {
        let describe = |block: &Block| (block.track, block.time_ns, block.is_keyframe, block.data.clone());
        assert_eq!(describe(after), describe(before));
        if before.track >= 2 {
            assert_eq!(after.duration_ns, before.duration_ns);
        }
    }
    assert!(before.iter().filter(|block| block.track == 1).all(|block| {
        let other = after.iter().find(|other| other.track == 1 && other.data == block.data);
        let discard_ns = |block: &Block| block.discard_ns.unwrap_or(0);
        other.is_some_and(|other| (discard_ns(other) - discard_ns(block)).abs() < 100_000)
    }));
    let (before, after) = [&file, &back]
        .map(|file| xmf_webm::Reader::new(Cursor::new(file)).unwrap().header().clone())
        .into();
    assert_eq!(after.title, before.title);
    assert_eq!(after.date_utc_ns, before.date_utc_ns);
    let chapters = |header: &SegmentHeader| -> Vec<_> {
        let chapters = header.chapters.iter();
        chapters
            .map(|chapter| (chapter.start_ns, chapter.titles[0].text.clone()))
            .collect()
    };
    assert_eq!(chapters(&after), chapters(&before));
    assert_eq!(after.tracks[0].language, before.tracks[0].language);
    assert_eq!(after.tracks[1].name, before.tracks[1].name);
    assert_eq!(after.tracks[1].codec_delay_ns, before.tracks[1].codec_delay_ns);
    assert_eq!(after.tracks[1].codec_private, before.tracks[1].codec_private);
    assert_eq!(after.tracks[2].codec_id, before.tracks[2].codec_id);
}

#[test]
fn what_describes_the_pictures_is_kept() {
    let mut header = SegmentHeader::new("test");
    header.is_matroska = true;
    let mut video = Track::video(CodecId::from(b"V_MPEG4/ISO/AVC".to_vec()), Dimensions::new(720, 480));
    video.is_forced = true;
    video.codec_private = Some(AVCC.to_vec());
    video.default_duration_ns = Some(40 * MS);
    let settings = video.video_settings_mut().unwrap();
    settings.cropping = Cropping {
        top: 2,
        bottom: 4,
        left: 8,
        right: 12,
    };
    settings.display_size = Some(Dimensions::new(933, 474));
    settings.stereo_mode = StereoMode::TopBottomLeftFirst;
    let point = |x, y| Some(Chromaticity { x, y });
    let mut mastering = MasteringMetadata::default();
    (mastering.red, mastering.green, mastering.blue) = (point(0.68, 0.32), point(0.265, 0.69), point(0.15, 0.06));
    mastering.white_point = point(0.3127, 0.329);
    (mastering.luminance_max, mastering.luminance_min) = (Some(1000.0), Some(0.005));
    settings.colour = Some(Colour {
        primaries: Some(9),
        transfer_characteristics: Some(16),
        matrix_coefficients: Some(9),
        range: Some(1),
        max_cll: Some(1000),
        max_fall: Some(400),
        mastering_metadata: Some(mastering),
        ..Colour::default()
    });
    header.add_track(video.clone()).unwrap();
    let blocks = [0, 1, 2].map(|index| block(0, index * 40 * MS, index == 0, &[0, 0, 0, 1, 5]));
    let file = to_file(header, &blocks);

    let (copy, _) = to_mp4(&file, UnsupportedTracks::Refuse).unwrap();
    let reader = xmf_mp4::file::Reader::new(Cursor::new(&copy)).unwrap();
    let entry = &reader.tracks()[0].entries[0];
    assert_eq!(entry.colour().unwrap().primaries, 9);
    assert_eq!(entry.content_light().unwrap().max_content, 1000);
    assert_eq!(entry.mastering_display().unwrap().max_luminance, 10_000_000);
    assert_eq!(entry.clean_aperture().unwrap().width, (700, 1));
    assert_eq!(entry.stereo_layout(), Some(StereoLayout::TopBottom));
    assert_eq!(reader.tracks()[0].roles(), [TrackRole::Forced]);

    let (back, _) = to_matroska(&copy, false).unwrap();
    let mut reader = xmf_webm::Reader::new_matroska(Cursor::new(&back)).unwrap();
    assert!(reader.next_frame().unwrap().is_some());
    let mut header = reader.header().clone();
    assert!(header.tracks[0].is_forced);
    let after = header.tracks[0].video_settings_mut().unwrap();
    let before = video.video_settings_mut().unwrap();
    assert_eq!(after.cropping, before.cropping);
    assert_eq!(after.display_size, before.display_size);
    assert_eq!(after.colour, before.colour);
    assert_eq!(after.stereo_mode, before.stereo_mode);
}

#[test]
fn it_is_known_for_whom_a_track_is() {
    let mut header = SegmentHeader::new("test");
    header.is_matroska = true;
    let mut text = Track::srt();
    text.purpose.hearing_impaired = Some(true);
    text.purpose.visual_impaired = Some(true);
    text.purpose.commentary = Some(true);
    header.add_track(text.clone()).unwrap();
    let file = to_file(header, &[block(0, 0, true, b"Hello")]);

    let mut reader = xmf_webm::Reader::new_complete(Cursor::new(&file)).unwrap();
    let (mut movie, _) = matroska_to_movie(&mut reader, Cursor::new(&file), UnsupportedTracks::Refuse).unwrap();
    let copy = movie.write(Vec::new(), Layout::IndexFirst).unwrap();
    let reader = xmf_mp4::file::Reader::new(Cursor::new(&copy)).unwrap();
    let roles = [
        TrackRole::HearingImpaired,
        TrackRole::VisualImpaired,
        TrackRole::Commentary,
    ];
    assert_eq!(reader.tracks()[0].roles(), roles);

    let (back, _) = to_matroska(&copy, false).unwrap();
    let reader = xmf_webm::Reader::new_complete(Cursor::new(&back)).unwrap();
    assert_eq!(reader.header().tracks[0].purpose, text.purpose);
}

#[test]
fn the_brightest_screens_keep_their_metadata() {
    let mut header = SegmentHeader::new("test");
    header.is_matroska = true;
    let mut video = Track::video(CodecId::from(b"V_MPEG4/ISO/AVC".to_vec()), Dimensions::new(64, 64));
    video.codec_private = Some(AVCC.to_vec());
    let point = |x, y| Some(Chromaticity { x, y });
    let mut mastering = MasteringMetadata::default();
    (mastering.red, mastering.green, mastering.blue) = (point(0.68, 0.32), point(0.265, 0.69), point(0.15, 0.06));
    mastering.white_point = point(0.3127, 0.329);
    // This is how Matroska files have 10000 cd/m2.
    (mastering.luminance_max, mastering.luminance_min) = (Some(9999.989), Some(0.0));
    video.video_settings_mut().unwrap().colour = Some(Colour {
        mastering_metadata: Some(mastering.clone()),
        ..Colour::default()
    });
    header.add_track(video).unwrap();
    let file = to_file(header, &[block(0, 0, true, &[0, 0, 0, 1, 5])]);

    let (copy, _) = to_mp4(&file, UnsupportedTracks::Refuse).unwrap();
    let reader = xmf_mp4::file::Reader::new(Cursor::new(&copy)).unwrap();
    let display = reader.tracks()[0].entries[0].mastering_display().unwrap();
    assert_eq!(display.max_luminance, 100_000_000);
    let (back, _) = to_matroska(&copy, false).unwrap();
    let mut header = xmf_webm::Reader::new_matroska(Cursor::new(&back))
        .unwrap()
        .header()
        .clone();
    let settings = header.tracks[0].video_settings_mut().unwrap();
    assert_eq!(settings.colour.as_ref().unwrap().mastering_metadata, Some(mastering));
}

#[test]
fn what_cannot_be_copied_is_told() {
    let mut header = SegmentHeader::new("test");
    header.is_matroska = true;
    header
        .add_track(Track::video(
            CodecId::from(b"V_THEORA".to_vec()),
            Dimensions::new(64, 48),
        ))
        .unwrap();
    let mut sound = Track::audio(CodecId::from(b"A_MPEG/L3".to_vec()), 44_100.0, 2);
    sound.codec_delay_ns = 0;
    header.add_track(sound).unwrap();
    header.add_track(Track::subtitles(b"S_TEXT/ASS".to_vec())).unwrap();
    header.add_track(Track::srt()).unwrap();
    let mut text = block(3, 10 * MS, true, b"{\\an8}Hello");
    text.duration_ns = Some(20 * MS);
    let blocks = [
        block(0, 0, true, &[1, 2]),
        block(1, 0, true, &[0xFF, 0xFB, 0x90, 0]),
        text,
    ];
    let file = to_file(header, &blocks);
    let track = |number, kind, codec: &str| LeftOut::Track {
        number,
        kind,
        codec: codec.to_owned(),
        reason: LeftOutReason::Codec,
    };
    let expected = [
        track(3, TrackKind::Text, "S_TEXT/ASS"),
        track(1, TrackKind::Video, "V_THEORA"),
    ];
    match to_mp4(&file, UnsupportedTracks::Refuse) {
        Err(RepackageError::Unsupported(left_out)) => assert_eq!(left_out, expected),
        other => panic!("{other:?}"),
    }
    let (copy, left_out) = to_mp4(&file, UnsupportedTracks::LeaveOut).unwrap();
    assert_eq!(left_out, expected);
    let codecs = |file: &[u8]| -> Vec<_> {
        let reader = xmf_mp4::file::Reader::new(Cursor::new(file)).unwrap();
        reader.tracks().iter().map(|track| track.entries[0].codec()).collect()
    };
    assert_eq!(codecs(&copy), [CodecName::Mp3, CodecName::TimedText]);
    let (back, _) = to_matroska(&copy, false).unwrap();
    let text = read_blocks(&back).pop().unwrap();
    assert_eq!((text.time_ns, text.duration_ns), (10 * MS, Some(20 * MS)));
    assert_eq!(text.data, b"Hello");
}

/// Makes a sample entry without boxes.
fn entry(kind: MediaKind, format: &[u8; 4]) -> Vec<u8> {
    // The number of the file that has the data, which must become 1.
    let start = [&format[..], &[0, 0, 0, 0, 0, 0, 0, 3]].concat();
    let fields = match kind {
        MediaKind::Video => [&[0; 16][..], &[0, 64, 0, 48], &[0; 50]].concat(),
        // Two channels, 16 bits, 44100 Hz.
        _ => [&[0; 8][..], &[0, 2, 0, 16, 0, 0, 0, 0, 0xAC, 0x44, 0, 0]].concat(),
    };
    let len = 4 + start.len() + fields.len();
    [&(len as u32).to_be_bytes()[..], &start, &fields].concat()
}

/// Makes an MP4 file with a track for each of these entries, with a packet.
fn mp4_from_entries(tracks: &[(MediaKind, &[u8; 4], &[u8])]) -> Vec<u8> {
    let mut builder = MovieBuilder::new();
    for (kind, format, packet) in tracks {
        let format = TrackFormat::from_entry(*kind, entry(*kind, format)).unwrap();
        let track = builder.add_track(NewTrack::new(format, 1000)).unwrap();
        builder
            .push(track, &NewPacket::new(0, packet).with_duration(20))
            .unwrap();
    }
    let mut movie = builder.finish(Cursor::new(Vec::new())).unwrap();
    movie.write(Vec::new(), Layout::IndexFirst).unwrap()
}

#[test]
fn codecs_without_a_name_keep_their_description() {
    let file = mp4_from_entries(&[
        (MediaKind::Video, b"AVdn", &[1, 2, 3]),
        (MediaKind::Audio, b"QDM2", &[4, 5]),
        (MediaKind::Video, b"apcn", b"\0\0\0\x0Aicpf\x06\x07"),
        (MediaKind::Audio, b"fl32", &[1, 2, 3, 4, 5, 6, 7, 8]),
        (MediaKind::Audio, b"ulaw", &[8, 9]),
        (MediaKind::Audio, b".mp1", &[0xFF, 0xFF, 0xA4, 0]),
    ]);
    let (copy, left_out) = to_matroska(&file, false).unwrap();
    assert_eq!(left_out, []);
    let mut reader = xmf_webm::Reader::new_matroska(Cursor::new(&copy)).unwrap();
    assert!(reader.next_frame().unwrap().is_some());
    let tracks = &reader.header().tracks;
    let ids: Vec<_> = tracks.iter().map(|track| track.codec_id.as_bytes()).collect();
    let expected = [
        &b"V_QUICKTIME"[..],
        b"A_QUICKTIME",
        b"V_PRORES",
        b"A_PCM/FLOAT/IEEE",
        b"A_MS/ACM",
        b"A_MPEG/L1",
    ];
    assert_eq!(ids, expected);
    let mut stored = entry(MediaKind::Video, b"AVdn");
    stored[15] = 1;
    assert_eq!(tracks[0].codec_private.as_deref(), Some(&stored[..]));
    assert_eq!(tracks[2].codec_private.as_deref(), Some(&b"apcn"[..]));
    let wave = tracks[4].codec_private.as_deref().unwrap();
    assert_eq!(wave, b"\x07\0\x02\0\x44\xAC\0\0\x88\x58\x01\0\x02\0\x08\0\0\0");
    let data: Vec<_> = read_blocks(&copy).into_iter().map(|block| block.data).collect();
    let expected: [&[u8]; 6] = [
        &[1, 2, 3],
        &[4, 5],
        &[6, 7],
        &[4, 3, 2, 1, 8, 7, 6, 5],
        &[8, 9],
        &[0xFF, 0xFF, 0xA4, 0],
    ];
    assert_eq!(data, expected);

    let (back, left_out) = to_mp4(&copy, UnsupportedTracks::LeaveOut).unwrap();
    assert!(
        matches!(&left_out[..], [LeftOut::Track { codec, reason: LeftOutReason::Codec, .. }] if codec == "V_PRORES"),
        "{left_out:?}"
    );
    let reader = xmf_mp4::file::Reader::new(Cursor::new(&back)).unwrap();
    let entries: Vec<_> = reader.tracks().iter().map(|track| &track.entries[0]).collect();
    assert_eq!(entries[0].as_bytes(), stored);
    assert_eq!(entries[1].format(), *b"QDM2");
    assert_eq!(entries[3].codec(), CodecName::MuLaw);
    assert_eq!(entries[3].audio().unwrap().channels, 2);
    assert_eq!(mp4_packets(&back, 1)[0].3, [4, 5]);

    // A WebM file can have none of them.
    let refused = to_matroska(&file, true);
    assert!(
        matches!(&refused, Err(RepackageError::Unsupported(tracks)) if tracks.len() == 6),
        "{refused:?}"
    );
}

#[test]
fn covers_and_chapters_are_kept() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n and a picture";
    const JPEG: &[u8] = b"\xFF\xD8\xFF and a picture";

    let mut builder = MovieBuilder::new();
    let format = TrackFormat::from_entry(MediaKind::Audio, entry(MediaKind::Audio, b"QDM2")).unwrap();
    let track = builder.add_track(NewTrack::new(format, 1000)).unwrap();
    builder
        .push(track, &NewPacket::new(0, &[1]).with_duration(5000))
        .unwrap();
    let mut movie = builder.finish(Cursor::new(Vec::new())).unwrap();
    let covers = [(CoverFormat::Png, PNG), (CoverFormat::Jpeg, JPEG)].map(|(format, data)| Cover { format, data });
    movie.set_covers(&covers);
    let file = movie.write(Vec::new(), Layout::IndexFirst).unwrap();

    let (copy, left_out) = to_matroska(&file, false).unwrap();
    assert_eq!(left_out, []);
    let mut reader = xmf_webm::Reader::new_matroska(Cursor::new(&copy)).unwrap();
    let names = reader.attachments().iter().map(|cover| cover.name.clone());
    assert_eq!(names.collect::<Vec<_>>(), [&b"cover.png"[..], b"cover_2.jpg"]);
    let mut buffer = [0; 64];
    let len = reader.read_attachment(1, 0, &mut buffer).unwrap();
    assert_eq!(&buffer[..len], JPEG);
    let (back, left_out) = to_mp4(&copy, UnsupportedTracks::Refuse).unwrap();
    assert_eq!(left_out, []);
    let reader = xmf_mp4::file::Reader::new(Cursor::new(&back)).unwrap();
    assert_eq!(reader.covers(), covers);

    // Chapters inside others come after them.
    let mut header = SegmentHeader::new("test");
    header.is_matroska = true;
    let mut sound = Track::audio(CodecId::from(b"A_AAC".to_vec()), 48_000.0, 2);
    sound.codec_private = Some(AAC.to_vec());
    header.add_track(sound).unwrap();
    let mut part = Chapter::new(0, "Part");
    part.chapters = vec![Chapter::new(0, "First"), Chapter::new(40 * MS, "Second")];
    part.chapters.push(Chapter::new(50 * MS, "Hidden"));
    part.chapters[2].is_hidden = true;
    header.chapters = vec![part, Chapter::new(80 * MS, "End")];
    let blocks: Vec<_> = (0..5).map(|index| block(0, index * 21 * MS, true, &[7; 5])).collect();
    let (copy, _) = to_mp4(&to_file(header, &blocks), UnsupportedTracks::Refuse).unwrap();
    let mut reader = xmf_mp4::file::Reader::new(Cursor::new(&copy)).unwrap();
    let chapters = reader.read_chapters().unwrap();
    let chapters: Vec<_> = chapters
        .iter()
        .map(|chapter| (chapter.start_ns / MS, chapter.title.as_str()))
        .collect();
    assert_eq!(chapters, [(0, "Part"), (0, "First"), (40, "Second"), (80, "End")]);
}

#[test]
fn the_ids_of_tracks_and_chapters_can_be_chosen() {
    let file = mp4_from_entries(&[(MediaKind::Audio, b"QDM2", &[1]), (MediaKind::Video, b"AVdn", &[2])]);
    let mut movie = xmf_mp4::file::Reader::new(Cursor::new(file)).unwrap().into_movie();
    let chapter = xmf_mp4::file::Chapter {
        start_ns: 0,
        title: "One".to_owned(),
    };
    movie.set_chapters(&[chapter]);
    let file = movie.write(Vec::new(), Layout::IndexFirst).unwrap();

    let ids = |first_track_uid| {
        let mut options = MatroskaOptions::default();
        options.first_track_uid = first_track_uid;
        let mut reader = xmf_mp4::file::Reader::new(Cursor::new(&file)).unwrap();
        let (copy, _) = movie_to_matroska(&mut reader, Cursor::new(Vec::new()), options).unwrap();
        let reader = xmf_webm::Reader::new_matroska(copy).unwrap();
        let header = reader.header();
        let tracks = header.tracks.iter().map(|track| track.uid.unwrap());
        let chapters = header.chapters.iter().map(|chapter| chapter.uid.unwrap());
        tracks.chain(chapters).collect::<Vec<_>>()
    };
    let random = ids(None);
    assert!(random.len() == 3 && random[0] != random[1] && random != ids(None));
    let first = u64::from(u32::MAX);
    assert_eq!(ids(NonZeroU32::new(u32::MAX)), [first, first + 1, first + 2]);
}

#[test]
fn files_are_only_created_for_what_can_be_copied() {
    let mut header = SegmentHeader::new("test");
    header.is_matroska = true;
    let mut sound = Track::audio(CodecId::from(b"A_AAC".to_vec()), 48_000.0, 2);
    sound.codec_private = Some(AAC.to_vec());
    header.add_track(sound).unwrap();
    let blocks: Vec<_> = (0..4).map(|index| block(0, index * 21 * MS, true, &[7; 5])).collect();
    let [mkv, mp4, webm] = ["sound.mkv", "sound.m4a", "sound.webm"].map(TempFile::new);
    fs::write(&mkv.0, to_file(header, &blocks)).unwrap();
    let copy = |input: &TempFile, output: &TempFile, format| {
        repackage_file(&input.0, &output.0, format, UnsupportedTracks::Refuse, NoZlib)
    };

    assert_eq!(RepackageFormat::from_path(&mp4.0), Some(RepackageFormat::Mp4));
    assert_eq!(
        RepackageFormat::from_path(Path::new("a.MKV")),
        Some(RepackageFormat::Matroska)
    );
    assert_eq!(RepackageFormat::from_path(Path::new("webm")), None);
    assert_eq!(copy(&mkv, &mp4, RepackageFormat::Mp4).unwrap(), []);
    let refused = copy(&mp4, &webm, RepackageFormat::WebM);
    assert!(matches!(refused, Err(RepackageError::Unsupported(_))), "{refused:?}");
    assert!(!webm.0.exists());
    let same = copy(&mkv, &webm, RepackageFormat::WebM);
    assert!(matches!(same, Err(RepackageError::SameFormat)), "{same:?}");
    let same = copy(&mp4, &mp4, RepackageFormat::Matroska);
    assert!(matches!(same, Err(RepackageError::Open(_))), "{same:?}");
    let missing = copy(&webm, &mp4, RepackageFormat::Mp4);
    assert!(matches!(missing, Err(RepackageError::Open(_))), "{missing:?}");
    let before = fs::read(&mkv.0).unwrap();
    assert_eq!(copy(&mp4, &mkv, RepackageFormat::Matroska).unwrap(), []);
    assert_eq!(
        read_blocks(&fs::read(&mkv.0).unwrap()).len(),
        read_blocks(&before).len()
    );
}
