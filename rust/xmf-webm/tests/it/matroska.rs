//! Tests of what only Matroska files that are not WebM have.

use std::io::Cursor;

use xmf_webm::{
    convert_to_webm, cut, shorten, CodecId, Dimensions, Frame, MuxError, Muxer, Packet, Reader, Recording,
    RemuxOptions, SegmentHeader, TextCue, TextKind, Track, UnsupportedTracks,
};

use crate::ebml::{
    element, uint, BLOCK_ADDITIONAL, BLOCK_ADDITIONS, BLOCK_ADD_ID, BLOCK_DURATION, BLOCK_MORE, CLUSTER, CODEC_PRIVATE,
    MAX_BLOCK_ADDITION_ID, SEEK, SEEK_HEAD, SEEK_ID, SEEK_POSITION,
};
use crate::files::{block, block_group, cluster, track, video_recording, video_track, Recording as Input, KEYFRAME};

const ATTACHMENTS: u32 = 0x1941_A469;
const ATTACHED_FILE: u32 = 0x61A7;
const FILE_DESCRIPTION: u32 = 0x467E;
const FILE_NAME: u32 = 0x466E;
const FILE_MEDIA_TYPE: u32 = 0x4660;
const FILE_DATA: u32 = 0x465C;

const MS: u64 = 1_000_000;

fn attached_file(name: &[u8], kind: &[u8], others: &[u8], data: &[u8]) -> Vec<u8> {
    let content = [
        element(FILE_NAME, name),
        element(FILE_MEDIA_TYPE, kind),
        others.to_vec(),
        element(FILE_DATA, data),
    ];
    element(ATTACHED_FILE, &content.concat())
}

fn attachments() -> Vec<u8> {
    let files = [
        attached_file(
            b"notes.txt\0",
            b"text/plain",
            &element(FILE_DESCRIPTION, b"About this"),
            b"0123456789",
        ),
        // Without content.
        element(ATTACHED_FILE, &element(FILE_NAME, b"nothing")),
        // A longer child than its parent.
        element(ATTACHED_FILE, &[0x46, 0x6E, 0x8F, b'a']),
        attached_file(b"..\\..\\x.exe", b"", &[], b""),
    ];
    element(ATTACHMENTS, &files.concat())
}

fn reader(file: &Input) -> Reader<Cursor<Vec<u8>>> {
    Reader::new(Cursor::new(file.encode())).expect("the file is valid")
}

fn check_attachments(mut reader: Reader<Cursor<Vec<u8>>>) {
    let texts: Vec<_> = reader
        .attachments()
        .iter()
        .map(|file| (file.name.clone(), file.media_type.clone(), file.size))
        .collect();
    let expected = [
        (b"notes.txt".to_vec(), b"text/plain".to_vec(), 10),
        (b"..\\..\\x.exe".to_vec(), Vec::new(), 0),
    ];
    assert_eq!(texts, expected);
    assert_eq!(reader.attachments()[0].description.as_deref(), Some(&b"About this"[..]));
    assert_eq!(reader.attachments()[1].description, None);

    let first = reader
        .next_frame()
        .expect("a frame")
        .map(|packet| packet.frame.data.to_vec());
    let mut buffer = [0; 4];
    let mut content = Vec::new();
    loop {
        let count = reader
            .read_attachment(0, content.len() as u64, &mut buffer)
            .expect("the content");
        if count == 0 {
            break;
        }
        content.extend_from_slice(&buffer[..count]);
    }
    assert_eq!(content, b"0123456789");
    for (index, offset) in [(0, 11), (0, u64::MAX), (1, 0), (2, 0)] {
        assert_eq!(reader.read_attachment(index, offset, &mut buffer).expect("nothing"), 0);
    }
    // This does not change which frame is next.
    let second = reader
        .next_frame()
        .expect("a frame")
        .map(|packet| packet.frame.data.to_vec());
    assert_ne!(first, second);
    assert!(second.is_some());
}

#[test]
fn attachments_are_read_in_pieces() {
    assert!(reader(&video_recording()).attachments().is_empty());
    // `tags` is what comes before the clusters.
    let mut before = video_recording();
    before.tags = attachments();
    check_attachments(reader(&before));
    check_attachments(reader(&before.live()));
}

#[test]
fn attachments_after_the_frames_need_a_seek_head() {
    let mut file = video_recording();
    file.trailer = attachments();
    assert!(reader(&file).attachments().is_empty());

    let seek_head = |position: u64| {
        let entry = [
            element(SEEK_ID, &ATTACHMENTS.to_be_bytes()),
            element(SEEK_POSITION, &position.to_be_bytes()),
        ];
        element(SEEK_HEAD, &element(SEEK, &entry.concat()))
    };
    let header_len = |file: &Input| {
        [&file.info, &file.tracks, &file.tags]
            .iter()
            .map(|part| part.len())
            .sum::<usize>()
    };
    let clusters_len: usize = file
        .clusters
        .iter()
        .map(|content| element(CLUSTER, content).len())
        .sum();
    file.tags = seek_head(0);
    file.tags = seek_head((header_len(&file) + clusters_len) as u64);
    check_attachments(reader(&file));

    // Up to where the file ends.
    let whole = file.encode();
    let missing = attachments().len() - 20;
    let mut reader = Reader::new(Cursor::new(whole[..whole.len() - missing].to_vec())).expect("the frames are there");
    assert!(reader.attachments().is_empty());
    assert!(reader.next_frame().expect("a frame").is_some());
}

/// The time, the duration and the text of each subtitle, in milliseconds.
fn subtitles(file: &[u8]) -> Vec<(u64, Option<u64>, String)> {
    let mut reader = Reader::new_matroska(Cursor::new(file)).expect("the file is valid");
    let tracks = &reader.header().tracks;
    let index = tracks
        .iter()
        .position(|track| track.codec_id == CodecId::Srt)
        .expect("subtitles");
    assert!(tracks[index].is_text());
    let mut texts = Vec::new();
    while let Some(packet) = reader.next_frame().expect("a frame") {
        if usize::from(packet.frame.track.get()) == index + 1 {
            let text = String::from_utf8_lossy(packet.frame.data).into_owned();
            texts.push((
                packet.frame.timestamp_ns / MS,
                packet.duration_ns.map(|duration| duration / MS),
                text,
            ));
        }
    }
    texts
}

const TEXT: &str = "<i>one</i>\r\ntwo";

fn file_with_subtitles() -> Vec<u8> {
    let mut header = SegmentHeader::new("test");
    let video = header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
        .expect("a track");
    let text = header.add_track(Track::srt()).expect("a track");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("a muxer");
    let refused = muxer.write_text(text, 0, None, &TextCue::new("WebVTT"));
    assert!(matches!(refused, Err(MuxError::InvalidFrame(_))));
    for index in 0..10 {
        let frame = Frame {
            track: video,
            timestamp_ns: index * 100 * MS,
            is_keyframe: index % 5 == 0,
            discard_padding_ns: None,
            data: b"picture",
        };
        muxer.write_frame(frame).expect("a picture");
        if index % 4 == 1 {
            let text = Frame {
                track: text,
                is_keyframe: true,
                data: TEXT.as_bytes(),
                ..frame
            };
            let mut packet = Packet::new(text);
            packet.duration_ns = Some(250 * MS);
            muxer.write_packet(packet).expect("a text");
        }
    }
    muxer.finalize().expect("the end").into_inner()
}

#[test]
fn srt_subtitles_are_only_for_who_asks() {
    let expected = |times: &[u64]| -> Vec<_> { times.iter().map(|time| (*time, Some(250), TEXT.to_owned())).collect() };
    let file = file_with_subtitles();
    let is_matroska = |file: &[u8]| file.windows(8).any(|bytes| bytes == b"matroska");
    assert!(is_matroska(&file));
    assert_eq!(subtitles(&file), expected(&[100, 500, 900]));

    let mut reader = Reader::new_matroska(Cursor::new(&file)).expect("the file is valid");
    let (part, _) = cut(&mut reader, 600 * MS, None, Cursor::new(Vec::new())).expect("a part");
    // It starts at the keyframe at 500 ms.
    assert!(is_matroska(part.get_ref()));
    assert_eq!(subtitles(part.get_ref()), expected(&[0, 400]));
    reader.refresh().expect("nothing new");
    assert_eq!(reader.header().tracks.len(), 2);

    // Without the other reader, the copies are WebM files.
    let mut reader = Reader::new(Cursor::new(&file)).expect("the file is valid");
    assert_eq!(reader.header().tracks.len(), 1);
    let (part, _) = cut(&mut reader, 0, None, Cursor::new(Vec::new())).expect("a part");
    let mut copies = vec![part];
    for keep_all in [false, true] {
        let mut options = RemuxOptions::default();
        options.keep_all = keep_all;
        let recording = Recording::parse_with(Cursor::new(&file), options).expect("the file is valid");
        copies.push(recording.remux(Cursor::new(Vec::new())).expect("a copy"));
    }
    for copy in copies {
        assert!(!is_matroska(copy.get_ref()));
        let copy = Reader::new_matroska(copy).expect("the copy is valid");
        assert_eq!(copy.header().tracks.len(), 1);
    }
}

/// File with VP8 and the WebVTT that `mkvmerge` writes.
pub(crate) fn file_with_matroska_webvtt() -> Input {
    let text = |timecode, data: &[u8], details: Option<&[u8]>| {
        let addition = |details| {
            let more = [uint(BLOCK_ADD_ID, 1), element(BLOCK_ADDITIONAL, details)];
            element(BLOCK_ADDITIONS, &element(BLOCK_MORE, &more.concat()))
        };
        let others = [uint(BLOCK_DURATION, 250), details.map(addition).unwrap_or_default()];
        block_group(2, timecode, data, &others)
    };
    let settings = [
        element(CODEC_PRIVATE, b"WEBVTT\n\nSTYLE\n::cue { color: red }"),
        uint(MAX_BLOCK_ADDITION_ID, 1),
    ];
    let first = text(
        100,
        b"one <00:00:00.050><b>two</b>\nthree",
        Some(b"line:0\nintro\nNOTE x"),
    );
    Input::new(
        &[video_track(1, &[]), track(2, 17, b"S_TEXT/WEBVTT", &settings.concat())],
        vec![cluster(
            500,
            &[
                block(1, 0, KEYFRAME, b"picture"),
                first,
                text(400, b"four", None),
                block(1, 500, KEYFRAME, b"picture"),
            ],
        )],
    )
}

#[test]
fn matroska_webvtt_is_read_as_in_webm() {
    let file = file_with_matroska_webvtt().encode();
    let mut expected = vec![
        (
            600,
            Some(250),
            "intro\nline:0\none <00:00:00.650><b>two</b>\nthree".to_owned(),
        ),
        (900, Some(250), "\n\nfour".to_owned()),
    ];
    let texts = |file: &[u8]| {
        let mut reader = Reader::new_matroska(Cursor::new(file)).expect("the file is valid");
        let text = reader.header().track_number(1).expect("two tracks");
        assert_eq!(reader.header().tracks[1].codec_id, CodecId::WebVtt(TextKind::Subtitles));
        let mut texts = Vec::new();
        while let Some(packet) = reader.next_frame().expect("a frame") {
            if packet.frame.track == text {
                assert!(packet.additions.is_empty());
                let data = String::from_utf8(packet.frame.data.to_vec()).expect("a text");
                texts.push((
                    packet.frame.timestamp_ns / MS,
                    packet.duration_ns.map(|ns| ns / MS),
                    data,
                ));
            }
        }
        texts
    };
    assert_eq!(texts(&file), expected);
    // Only a reader that asks for it has this track.
    assert_eq!(Reader::new(Cursor::new(&file)).expect("valid").header().tracks.len(), 1);

    let mut reader = Reader::new_matroska(Cursor::new(&file)).expect("the file is valid");
    let styles = reader.header().tracks[1].codec_private.as_deref();
    assert_eq!(styles, Some(&b"WEBVTT\n\nSTYLE\n::cue { color: red }"[..]));

    let output = || Cursor::new(Vec::new());
    let (copy, left_out) = convert_to_webm(&mut reader, output(), UnsupportedTracks::Refuse).expect("a copy");
    assert!(left_out.is_empty());
    assert_eq!(texts(copy.get_ref()), expected);
    let copy = Reader::new(copy).expect("the copy is valid");
    assert!(!copy.is_matroska());
    assert_eq!(copy.header().tracks[1].codec_private, None);
    assert_eq!(copy.header().tracks[1].max_block_addition_id, 0);

    let (short, _) = shorten(&mut reader, output(), 1000 * MS, |_, _| true).expect("a copy");
    assert_eq!(texts(short.get_ref()), expected);
    let (part, _) = cut(&mut reader, 0, None, output()).expect("a copy");
    // The file starts at its first keyframe.
    let start = texts(part.get_ref())[0].0;
    for text in &mut expected {
        text.0 -= 600 - start;
    }
    assert_eq!(texts(part.get_ref()), expected);
}
