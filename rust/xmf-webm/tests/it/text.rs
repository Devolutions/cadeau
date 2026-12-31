//! Tests of text tracks, chapters and tags.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::io::Cursor;

use xmf_webm::{
    Chapter, ChapterTitle, CodecId, Dimensions, Frame, MuxError, Muxer, Reader, Recording, RemuxOptions, SegmentHeader,
    SimpleTag, Tag, TagTarget, TextCue, TextKind, Track, TrackNumber,
};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000 * MS;

fn picture(track: TrackNumber, timestamp_ns: u64) -> Frame<'static> {
    Frame {
        track,
        timestamp_ns,
        is_keyframe: true,
        discard_padding_ns: None,
        data: b"picture",
    }
}

fn header() -> (SegmentHeader, TrackNumber, TrackNumber) {
    let mut header = SegmentHeader::new("test");
    let events = header.add_track(Track::text(TextKind::Metadata)).unwrap();
    let video = header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
        .unwrap();
    (header, video, events)
}

/// Time, duration and data, in milliseconds.
type ReadText = (u64, Option<u64>, String);

fn read_texts(file: &[u8], track: u8) -> Vec<ReadText> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let mut texts = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        if packet.frame.track.get() == track {
            assert!(packet.frame.is_keyframe);
            let duration = packet.duration_ns.map(|duration| duration / MS);
            let text = String::from_utf8(packet.frame.data.to_vec()).unwrap();
            texts.push((packet.frame.timestamp_ns / MS, duration, text));
        }
    }
    texts
}

fn texts() -> [ReadText; 4] {
    [
        (0, Some(500), "\n\nfirst".to_owned()),
        (1_500, Some(1), "id\nline:0\nsecond\nline".to_owned()),
        (1_600, None, "\n\n".to_owned()),
        // The picture before is too far.
        (80_000, Some(60_000), "\n\nlast".to_owned()),
    ]
}

fn file_with_texts(is_live: bool) -> Vec<u8> {
    fn write<W: std::io::Write>(muxer: &mut Muxer<W>, video: TrackNumber, events: TrackNumber) {
        muxer.write_frame(picture(video, 0)).unwrap();
        muxer
            .write_text(events, 0, Some(500 * MS), &TextCue::new("first"))
            .unwrap();
        muxer.write_frame(picture(video, SECOND)).unwrap();
        let cue = TextCue {
            identifier: "id",
            settings: "line:0",
            text: "second\nline",
        };
        // Shorter than the unit of the file.
        muxer.write_text(events, 1_500 * MS, Some(10), &cue).unwrap();
        muxer.write_text(events, 1_600 * MS, None, &TextCue::new("")).unwrap();
        muxer.write_frame(picture(video, 2 * SECOND)).unwrap();
        muxer
            .write_text(events, 80 * SECOND, Some(60 * SECOND), &TextCue::new("last"))
            .unwrap();
    }

    let (header, video, events) = header();
    if is_live {
        let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
        write(&mut muxer, video, events);
        muxer.finalize().unwrap()
    } else {
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        write(&mut muxer, video, events);
        muxer.finalize().unwrap().into_inner()
    }
}

fn keep_all() -> RemuxOptions {
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    options
}

fn remux(file: &[u8], options: RemuxOptions) -> Vec<u8> {
    let recording = Recording::parse_with(Cursor::new(file), options).unwrap();
    recording.remux(Cursor::new(Vec::new())).unwrap().into_inner()
}

#[test]
fn texts_are_written_read_and_copied() {
    for is_live in [false, true] {
        let file = file_with_texts(is_live);
        assert_eq!(read_texts(&file, 1), texts());

        let copy = remux(&file, keep_all());
        assert_eq!(read_texts(&copy, 1), texts());
        let reader = Reader::new(Cursor::new(&copy)).unwrap();
        let track = &reader.header().tracks[0];
        assert_eq!(track.codec_id, CodecId::WebVtt(TextKind::Metadata));
        assert!(track.is_text() && !track.is_default);

        // libxmf drops the text.
        let copy = remux(&file, RemuxOptions::default());
        assert_eq!(Reader::new(Cursor::new(&copy)).unwrap().header().tracks.len(), 1);

        let mut reader = Reader::new(Cursor::new(&file)).unwrap();
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), reader.header().clone()).unwrap();
        while let Some(packet) = reader.next_frame().unwrap() {
            muxer.write_packet(packet).unwrap();
        }
        assert_eq!(read_texts(&muxer.finalize().unwrap().into_inner(), 1), texts());
    }
}

#[test]
fn a_track_can_be_read_alone() {
    let file = file_with_texts(false);
    let mut reader = Reader::new(Cursor::new(&file)).unwrap();
    let video = reader.next_frame().unwrap().unwrap().frame.track;
    assert_eq!(video.get(), 2);
    reader.set_track_enabled(video, false);
    // Seeking still uses the pictures.
    assert_eq!(reader.seek(1_600 * MS).unwrap(), Some(SECOND));
    let mut times = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        assert_eq!(packet.frame.track.get(), 1);
        times.push(packet.frame.timestamp_ns / MS);
    }
    assert_eq!(times, [1_500, 1_600, 80_000]);
    reader.set_track_enabled(video, true);
    reader.seek(0).unwrap();
    assert_eq!(reader.next_frame().unwrap().unwrap().frame.track, video);
}

#[test]
fn wrong_texts_are_refused() {
    let (header, video, events) = header();
    let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
    let cue = TextCue::new("text");
    assert!(matches!(
        muxer.write_text(video, 0, None, &cue),
        Err(MuxError::InvalidFrame(_))
    ));
    assert!(matches!(
        muxer.write_frame(picture(events, 0)),
        Err(MuxError::InvalidFrame(_))
    ));
    let settings = TextCue {
        settings: "a\nb",
        ..cue
    };
    assert!(matches!(
        muxer.write_text(events, 0, None, &settings),
        Err(MuxError::InvalidFrame(_))
    ));
    muxer.write_frame(picture(video, SECOND)).unwrap();
    assert!(matches!(
        muxer.write_text(events, 0, None, &cue),
        Err(MuxError::NonMonotonicTimestamp { .. })
    ));

    let mut header = SegmentHeader::new("test");
    let mut track = Track::text(TextKind::Captions);
    track.codec_id = CodecId::Vp8;
    header.add_track(track).unwrap();
    assert!(matches!(
        Muxer::new_live(Vec::new(), header),
        Err(MuxError::InvalidHeader(_))
    ));
}

fn chapters() -> [Chapter; 3] {
    let mut first = Chapter::new(0, "Start");
    first.uid = Some(u64::MAX);
    first.end_ns = Some(400 * MS);
    first.titles.push(ChapterTitle {
        text: "Début".into(),
        language: Some(b"fre".to_vec()),
        language_bcp47: Some(b"fr-CA".to_vec()),
        countries: vec![b"ca".to_vec(), b"fr".to_vec()],
    });
    first.string_uid = Some(b"start".to_vec());
    let mut second = Chapter::new(SECOND, "Alert");
    second.uid = Some(2);
    let mut third = Chapter::new(SECOND + 1, "");
    (third.uid, third.titles) = (Some(3), Vec::new());
    [first, second, third]
}

fn tags(video: TrackNumber) -> [Tag; 3] {
    let mut nested = Tag::new("USER", "é");
    nested.simple_tags[0].language = Some(b"fre".to_vec());
    nested.simple_tags[0].simple_tags = Tag::new("DOMAIN", "example.org").simple_tags;
    nested.simple_tags.extend(Tag::new("HOST", "server").simple_tags);
    let mut of_track = Tag::new("TITLE", "Screen");
    of_track.targets = vec![TagTarget::Track(video)];
    of_track.level = Some(30);
    let mut of_chapter = Tag::new("COMMENT", "Look");
    of_chapter.targets = vec![TagTarget::Chapter(2)];
    [nested, of_track, of_chapter]
}

/// The languages that are absent from a title are read as English.
fn without_english(chapters: &[Chapter]) -> Vec<Chapter> {
    let mut chapters = chapters.to_vec();
    for title in chapters.iter_mut().flat_map(|chapter| &mut chapter.titles) {
        title.language = title.language.take().filter(|language| language != b"eng");
    }
    chapters
}

#[test]
fn chapters_and_tags_can_be_at_the_start_or_at_the_end() {
    for is_at_end in [false, true] {
        let (mut header, video, _) = header();
        if !is_at_end {
            header.chapters = chapters().to_vec();
            header.tags = tags(video).to_vec();
        }
        header.tags.push(Tag::new("FIRST", "1"));
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        muxer.write_frame(picture(video, 0)).unwrap();
        if is_at_end {
            // Their order does not matter.
            for chapter in chapters().into_iter().rev() {
                muxer.add_chapter(chapter).unwrap();
            }
            for tag in tags(video) {
                muxer.add_tag(tag).unwrap();
            }
        } else {
            assert!(muxer.add_chapter(Chapter::default()).is_err());
        }
        muxer.write_frame(picture(video, SECOND)).unwrap();
        let file = muxer.finalize().unwrap().into_inner();

        let mut expected_tags = tags(video).to_vec();
        expected_tags.insert(if is_at_end { 0 } else { 3 }, Tag::new("FIRST", "1"));
        for file in [remux(&file, keep_all()), file] {
            let reader = Reader::new(Cursor::new(&file)).unwrap();
            assert_eq!(without_english(&reader.header().chapters), chapters());
            assert_eq!(reader.header().tags, expected_tags);
        }
    }
}

#[test]
fn chapters_and_tags_at_the_end_of_a_live_recording_are_copied() {
    let (header, video, _) = header();
    let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
    muxer.write_frame(picture(video, 0)).unwrap();
    muxer.add_chapter(Chapter::new(0, "Only")).unwrap();
    muxer.add_tag(Tag::new("USER", "me")).unwrap();
    let file = muxer.finalize().unwrap();

    // Nothing tells the reader where they are.
    let reader = Reader::new(Cursor::new(&file)).unwrap();
    assert!(reader.header().chapters.is_empty() && reader.header().tags.is_empty());

    let copy = remux(&file, keep_all());
    let reader = Reader::new(Cursor::new(&copy)).unwrap();
    assert_eq!(reader.header().chapters[0].titles[0].text, b"Only");
    assert_eq!(reader.header().tags, [Tag::new("USER", "me")]);
}

#[test]
fn the_reader_finds_what_was_added_at_the_end() {
    let (header, video, _) = header();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    muxer.write_frame(picture(video, 0)).unwrap();
    muxer.add_chapter(Chapter::new(0, "Only")).unwrap();
    let unfinished = muxer.get_mut().get_ref().clone();
    let finished = muxer.finalize().unwrap().into_inner();

    let file = std::env::temp_dir().join(format!("xmf-webm-{}-chapters.webm", std::process::id()));
    std::fs::write(&file, unfinished).unwrap();
    let mut reader = Reader::new(std::fs::File::open(&file).unwrap()).unwrap();
    assert!(reader.next_frame().unwrap().is_some());
    assert!(reader.header().chapters.is_empty());
    std::fs::write(&file, finished).unwrap();
    reader.refresh().unwrap();
    assert_eq!(reader.header().chapters.len(), 1);
    assert!(reader.next_frame().unwrap().is_none());
    drop(reader);
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn invalid_chapters_and_tags_are_refused() {
    let (mut header, video, _) = header();
    let mut chapter = Chapter::new(SECOND, "backward");
    chapter.end_ns = Some(0);
    let unknown = Track::text(TextKind::Metadata);
    let mut other = SegmentHeader::new("other");
    for _ in 0..3 {
        other.add_track(unknown.clone()).unwrap();
    }
    let mut tag = Tag::new("A", "B");
    tag.targets = vec![TagTarget::Track(other.add_track(unknown).unwrap())];

    let mut muxer = Muxer::new_live(Vec::new(), header.clone()).unwrap();
    assert!(matches!(
        muxer.add_chapter(chapter.clone()),
        Err(MuxError::InvalidHeader(_))
    ));
    assert!(matches!(muxer.add_tag(tag.clone()), Err(MuxError::UnknownTrack(_))));
    muxer.write_frame(picture(video, 0)).unwrap();

    header.tags.push(tag);
    assert!(Muxer::new_live(Vec::new(), header.clone()).is_err());
    header.tags.clear();
    header.chapters.push(chapter);
    assert!(Muxer::new_live(Vec::new(), header).is_err());
}

/// A file cut or damaged anywhere never makes the reader or the remuxer panic, or hang.
#[test]
fn damaged_metadata_is_not_trusted() {
    let (mut header, video, events) = header();
    header.chapters = chapters().to_vec();
    header.tags = tags(video).to_vec();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    muxer.write_frame(picture(video, 0)).unwrap();
    muxer.write_text(events, 0, Some(MS), &TextCue::new("text")).unwrap();
    muxer.add_tag(Tag::new("LAST", "1")).unwrap();
    let file = muxer.finalize().unwrap().into_inner();

    let read = |file: &[u8]| {
        if let Ok(mut reader) = Reader::new(Cursor::new(file)) {
            while let Ok(Some(_)) = reader.next_frame() {}
        }
        if let Ok(recording) = Recording::parse_with(Cursor::new(file), keep_all()) {
            // The result does not matter.
            let _ = recording.remux(Cursor::new(Vec::new()));
        }
    };
    for index in 0..file.len() {
        read(&file[..index]);
        for value in [0, 1, 0x7F, 0x80, 0xFF, file[index] ^ 1, file[index].wrapping_add(1)] {
            let mut damaged = file.clone();
            damaged[index] = value;
            read(&damaged);
        }
    }
}

/// Tags inside tags, and chapters inside chapters, as deep as the file allows.
#[test]
fn deep_files_are_read() {
    fn element(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(payload.len() as u64 | 1 << 56).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }
    let mut chapter = Vec::new();
    let mut tag = Vec::new();
    for _ in 0..2_000 {
        let mut payload = element(&[0x91], &[1]);
        payload.extend(chapter);
        chapter = element(&[0xB6], &payload);
        let mut payload = element(&[0x45, 0xA3], b"NAME");
        payload.extend(element(&[0x44, 0x87], b"value"));
        payload.extend(tag);
        tag = element(&[0x67, 0xC8], &payload);
    }
    let (header, video, _) = header();
    let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
    muxer.write_frame(picture(video, 0)).unwrap();
    let mut file = muxer.finalize().unwrap();
    file.extend(element(&[0x10, 0x43, 0xA7, 0x70], &element(&[0x45, 0xB9], &chapter)));
    file.extend(element(&[0x12, 0x54, 0xC3, 0x67], &element(&[0x73, 0x73], &tag)));

    let recording = Recording::parse_with(Cursor::new(&file), keep_all()).unwrap();
    assert_eq!(recording.header().chapters.len(), 2_000);
    let mut depth = 0;
    let mut tags: &[SimpleTag] = &recording.header().tags[0].simple_tags;
    while let Some(tag) = tags.first() {
        depth += 1;
        tags = &tag.simple_tags;
    }
    assert_eq!(depth, 8);
}
