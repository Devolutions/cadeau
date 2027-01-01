//! Tests of the conversion of Matroska files to WebM.

use std::fs;
use std::io::Cursor;

use xmf_webm::{
    convert_file_to_webm, convert_to_webm, left_out_of_webm, Chapter, CodecId, Dimensions, Frame, LeftOutTrack, Muxer,
    Packet, Reader, RemuxError, SegmentHeader, Tag, TagTarget, TextCue, TextKind, Track, TrackKind, UnsupportedTracks,
    ZlibDecoder,
};

use crate::ebml::{element, uint, CONTENT_COMPRESSION, CONTENT_COMP_ALGO, CONTENT_ENCODING, CONTENT_ENCODINGS, VIDEO};
use crate::ebml::{PIXEL_HEIGHT, PIXEL_WIDTH};
use crate::files::{self, audio_track, block, block_group, cluster, track, TempDir, DELTA, KEYFRAME};

const MS: u64 = 1_000_000;

/// Repeats the data twice.
struct Twice;

impl ZlibDecoder for Twice {
    fn decompress(&self, data: &[u8], _: usize) -> Option<Vec<u8>> {
        Some(data.repeat(2))
    }
}

fn is_webm(file: &[u8]) -> bool {
    let is_webm = file.windows(4).any(|bytes| bytes == b"webm");
    let reader = Reader::new(Cursor::new(file)).expect("the file is valid");
    assert_eq!(reader.is_matroska(), !is_webm);
    is_webm
}

/// Number, type and codec of a track.
type LeftOut = (u64, TrackKind, &'static str);

fn describe(tracks: &[LeftOutTrack]) -> Vec<LeftOut> {
    const CODECS: [&str; 5] = ["V_MPEG4/ISO/AVC", "A_AAC", "S_TEXT/ASS", "S_TEXT/UTF8", "V_VP8"];
    let to_codec = |id: &[u8]| CODECS.into_iter().find(|codec| codec.as_bytes() == id);
    let describe = |track: &LeftOutTrack| (track.number, track.kind, to_codec(&track.codec_id).expect("a codec"));
    tracks.iter().map(describe).collect()
}

fn refused(error: RemuxError) -> Vec<LeftOut> {
    match error {
        RemuxError::Unsupported { left_out } => describe(&left_out),
        error => panic!("another error: {error:?}"),
    }
}

fn convert(file: &[u8], unsupported: UnsupportedTracks) -> Result<(Vec<u8>, Vec<LeftOut>), RemuxError> {
    let mut reader = Reader::new_matroska(Cursor::new(file)).expect("the file is valid");
    reader.set_zlib_decoder(Twice);
    let (output, left_out) = convert_to_webm(&mut reader, Cursor::new(Vec::new()), unsupported)?;
    Ok((output.into_inner(), describe(&left_out)))
}

#[test]
fn the_tracks_that_are_left_out_are_known_before() {
    let file = mixed_file();
    let lost = [
        (1, TrackKind::Video, "V_MPEG4/ISO/AVC"),
        (2, TrackKind::Text, "S_TEXT/UTF8"),
        (4, TrackKind::Audio, "A_AAC"),
    ];
    let usual = Reader::new(Cursor::new(&file)).expect("the file is valid");
    assert_eq!(describe(&left_out_of_webm(&usual)), lost);

    let mut reader = Reader::new_matroska(Cursor::new(&file)).expect("the file is valid");
    let expected = left_out_of_webm(&reader);
    assert_eq!(describe(&expected), [lost[0], lost[2]]);
    let output = Cursor::new(Vec::new());
    let (_, left_out) = convert_to_webm(&mut reader, output, UnsupportedTracks::LeaveOut).expect("a copy");
    assert_eq!(left_out, expected);
}

/// Time in milliseconds, codec and data of each frame.
fn frames(file: &[u8]) -> Vec<(u64, CodecId, String)> {
    let mut reader = Reader::new_matroska(Cursor::new(file)).expect("the file is valid");
    let tracks = reader.header().tracks.clone();
    let mut frames = Vec::new();
    while let Some(packet) = reader.next_frame().expect("a frame") {
        let codec = tracks[usize::from(packet.frame.track.get()) - 1].codec_id.clone();
        let data = String::from_utf8_lossy(packet.frame.data).into_owned();
        frames.push((packet.frame.timestamp_ns / MS, codec, data));
    }
    frames
}

/// File with H.264, SRT, VP8 and AAC, in this order.
fn mixed_file() -> Vec<u8> {
    let other = |id: &[u8]| CodecId::Other(id.to_vec());
    let mut header = SegmentHeader::new("test");
    let size = Dimensions::new(64, 48);
    let h264 = header
        .add_track(Track::video(other(b"V_MPEG4/ISO/AVC"), size))
        .expect("a track");
    let mut subtitles = Track::srt();
    subtitles.name = Some(b"English".to_vec());
    subtitles.language = Some(b"eng".to_vec());
    subtitles.is_forced = true;
    let srt = header.add_track(subtitles).expect("a track");
    let vp8 = header.add_track(Track::video(CodecId::Vp8, size)).expect("a track");
    let aac = header
        .add_track(Track::audio(other(b"A_AAC"), 48000.0, 2))
        .expect("a track");
    header.cues_track = Some(vp8);
    header.chapters.push(Chapter::new(40 * MS, "Middle"));
    for track in [h264, srt, vp8] {
        let mut tag = Tag::new("TITLE", &format!("track {}", track.get()));
        tag.targets.push(TagTarget::Track(track));

        header.tags.push(tag);
    }

    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("a muxer");
    for index in 0..5 {
        for (track, data) in [(h264, "h264"), (vp8, "vp8"), (srt, "<i>a</i> & b"), (aac, "aac")] {
            let mut packet = Packet::new(Frame {
                track,
                timestamp_ns: index * 40 * MS,
                is_keyframe: index == 0 || track != vp8,
                discard_padding_ns: None,
                data: data.as_bytes(),
            });
            packet.duration_ns = Some(30 * MS).filter(|_| track == srt);
            muxer.write_packet(packet).expect("a frame");
        }
    }
    muxer.finalize().expect("the end").into_inner()
}

#[test]
fn only_the_tracks_of_webm_are_copied() {
    let file = mixed_file();
    assert!(!is_webm(&file));
    let lost = [(1, TrackKind::Video, "V_MPEG4/ISO/AVC"), (4, TrackKind::Audio, "A_AAC")];
    let error = convert(&file, UnsupportedTracks::Refuse).expect_err("two tracks are not for WebM");
    assert_eq!(refused(error), lost);

    let (copy, left_out) = convert(&file, UnsupportedTracks::LeaveOut).expect("a copy");
    assert_eq!(left_out, lost);
    assert!(is_webm(&copy));
    let subtitles = CodecId::WebVtt(TextKind::Subtitles);
    let expected: Vec<_> = (0..5)
        .flat_map(|index| {
            [
                (index * 40, CodecId::Vp8, "vp8".to_owned()),
                (index * 40, subtitles.clone(), "\n\n<i>a</i> &amp; b".to_owned()),
            ]
        })
        .collect();
    let mut copied = frames(&copy);
    copied.sort_by_key(|(time, codec, _)| (*time, *codec != CodecId::Vp8));
    assert_eq!(copied, expected);

    let mut reader = Reader::new(Cursor::new(&copy)).expect("the copy is valid");
    let header = reader.header().clone();
    let text = &header.tracks[0];
    assert_eq!(text.name.as_deref(), Some(&b"English"[..]));
    assert_eq!(text.language.as_deref(), Some(&b"eng"[..]));
    assert!(text.is_forced);
    assert_eq!(header.chapters.len(), 1);
    // The tags follow their tracks.
    let tags: Vec<_> = header
        .tags
        .iter()
        .map(|tag| (tag.targets.clone(), tag.simple_tags[0].value.clone()))
        .collect();
    let target = |index| {
        header
            .track_number(index)
            .map(TagTarget::Track)
            .into_iter()
            .collect::<Vec<_>>()
    };
    let expected = [(target(0), b"track 2".to_vec()), (target(1), b"track 3".to_vec())];
    assert_eq!(tags, expected);
    assert_eq!(
        reader.duration_ns(),
        Reader::new(Cursor::new(&file)).expect("valid").duration_ns()
    );
    let packet = loop {
        let packet = reader.next_frame().expect("a frame").expect("a text");
        if packet.duration_ns.is_some() {
            break packet;
        }
    };
    assert_eq!(packet.duration_ns, Some(30 * MS));
    assert_eq!(
        TextCue::parse(packet.frame.data).expect("a cue").text,
        "<i>a</i> &amp; b"
    );

    // A second conversion has nothing to do.
    let (again, left_out) = convert(&copy, UnsupportedTracks::Refuse).expect("a copy");
    assert_eq!(left_out, []);
    assert_eq!(frames(&again), frames(&copy));
}

#[test]
fn compressed_tracks_and_unknown_texts() {
    let size = element(VIDEO, &[uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)].concat());
    let compressed = |algorithm| {
        let compression = element(CONTENT_COMPRESSION, &uint(CONTENT_COMP_ALGO, algorithm));
        element(CONTENT_ENCODINGS, &element(CONTENT_ENCODING, &compression))
    };
    let file = |algorithm| {
        let video = [size.clone(), compressed(algorithm)].concat();
        files::Recording::new(
            &[
                track(1, 1, b"V_VP8", &video),
                audio_track(2),
                track(3, 17, b"S_TEXT/ASS", &[]),
                track(4, 17, b"S_TEXT/UTF8", &compressed(algorithm)),
            ],
            vec![cluster(
                0,
                &[
                    block(1, 0, KEYFRAME, b"ab"),
                    block(2, 1, KEYFRAME, b"sound"),
                    block_group(4, 2, b"<b>x</b> ", &[]),
                    // Nothing to show.
                    block_group(4, 3, b" ", &[]),
                    block(3, 4, KEYFRAME, b"ass"),
                    block(1, 40, DELTA, b"cd"),
                ],
            )],
        )
        .encode()
    };
    let texts = |file: &[u8]| -> Vec<String> { frames(file).into_iter().map(|(_, _, data)| data).collect() };

    let (copy, left_out) = convert(&file(0), UnsupportedTracks::Refuse).expect("a copy");
    let ass = (3, TrackKind::Text, "S_TEXT/ASS");
    assert_eq!(left_out, [ass]);
    let mut found = texts(&copy);
    found.sort();
    assert_eq!(found, ["\n\n<b>x</b> <b>x</b> ", "abab", "cdcd", "sound"]);

    // bzlib. Losing the text is not an error, but losing the video is.
    let lost = vec![(1, TrackKind::Video, "V_VP8"), ass, (4, TrackKind::Text, "S_TEXT/UTF8")];
    let error = convert(&file(1), UnsupportedTracks::Refuse).expect_err("the video cannot be read");
    assert_eq!(refused(error), lost);
    let (copy, left_out) = convert(&file(1), UnsupportedTracks::LeaveOut).expect("a copy");
    assert_eq!((texts(&copy), left_out), (vec!["sound".to_owned()], lost));
}

#[test]
fn something_must_be_left() {
    let mut header = SegmentHeader::new("test");
    let aac = header
        .add_track(Track::audio(CodecId::Other(b"A_AAC".to_vec()), 48000.0, 2))
        .expect("a track");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("a muxer");
    let frame = Frame {
        track: aac,
        timestamp_ns: 0,
        is_keyframe: true,
        discard_padding_ns: None,
        data: b"sound",
    };
    muxer.write_frame(frame).expect("a frame");
    let file = muxer.finalize().expect("the end").into_inner();
    let result = convert(&file, UnsupportedTracks::LeaveOut);
    assert!(matches!(result, Err(RemuxError::NothingToCopy)));
}

#[test]
fn files_are_only_replaced_when_there_is_a_copy() {
    let directory = TempDir::new("convert");
    let (input, output) = (directory.join("a.mkv"), directory.join("b.webm"));
    let content = mixed_file();
    fs::write(&input, &content).expect("the input");
    fs::write(&output, b"before").expect("the output");
    let result = convert_file_to_webm(&input, &output, UnsupportedTracks::Refuse, Twice);
    assert_eq!(refused(result.expect_err("two tracks are not for WebM")).len(), 2);
    assert_eq!(fs::read(&output).expect("the output"), b"before");

    let same = convert_file_to_webm(&input, &input, UnsupportedTracks::LeaveOut, Twice);
    assert!(matches!(same, Err(RemuxError::Open(_))));
    assert!(fs::read(&input).expect("the input") == content);

    let left_out = convert_file_to_webm(&input, &output, UnsupportedTracks::LeaveOut, Twice).expect("a copy");
    assert_eq!(left_out.len(), 2);
    let (expected, _) = convert(&content, UnsupportedTracks::LeaveOut).expect("a copy");
    assert_eq!(frames(&fs::read(&output).expect("the output")), frames(&expected));
}

#[test]
fn interrupted_files_get_a_duration() {
    let video = files::video_recording();
    let whole = Reader::new(Cursor::new(video.encode())).expect("valid").duration_ns();
    let (copy, _) = convert(&video.live().encode(), UnsupportedTracks::Refuse).expect("a copy");
    let duration_ns = Reader::new(Cursor::new(copy)).expect("valid").duration_ns();
    assert!(
        duration_ns.is_some_and(|duration| duration > 0),
        "{duration_ns:?}, {whole:?}"
    );
}
