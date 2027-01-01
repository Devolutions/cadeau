//! Tests of what Matroska files have besides their tracks: attached files, lists of chapters, and IDs.

use std::io::Cursor;

use xmf_webm::{
    cut, join, shorten, split, Attachment, Chapter, ChapterList, CodecId, CopyWriter, Dimensions, Edition, Frame,
    Muxer, OtherElement, Packet, ParseError, Reader, Recording, Recovery, RemuxError, RemuxOptions, SegmentHeader,
    SplitLimits, Tag, TagTarget, Track,
};

use crate::ebml::{
    element, uint, File, CHAPTERS, CHAPTER_ATOM, CHAPTER_TIME_START, EDITION_ENTRY, INFO, PIXEL_HEIGHT, PIXEL_WIDTH,
    SEEK, SEEK_HEAD, SEEK_ID, SEEK_POSITION, TAG, TAGS, TARGETS, TIMECODE_SCALE, VIDEO,
};
use crate::files::{block, cluster, detailed_recording, simple_tag, track, Recording as Input, DELTA, KEYFRAME};

const ATTACHMENTS: u32 = 0x1941_A469;
const ATTACHED_FILE: u32 = 0x61A7;
const FILE_NAME: u32 = 0x466E;
const FILE_MEDIA_TYPE: u32 = 0x4660;
const FILE_DATA: u32 = 0x465C;
const FILE_UID: u32 = 0x46AE;
/// Of an attached file, but unknown.
const FILE_REFERRAL: u32 = 0x4675;
const ATTACHMENT_LINK: u32 = 0x7446;

const EDITION_UID: u32 = 0x45BC;
const EDITION_FLAG_HIDDEN: u32 = 0x45BD;
const EDITION_FLAG_DEFAULT: u32 = 0x45DB;
const EDITION_FLAG_ORDERED: u32 = 0x45DD;
const EDITION_DISPLAY: u32 = 0x4520;
const CHAPTER_UID: u32 = 0x73C4;
const CHAPTER_TIME_END: u32 = 0x92;
const CHAPTER_FLAG_HIDDEN: u32 = 0x98;
const CHAPTER_FLAG_ENABLED: u32 = 0x4598;
const CHAPTER_SEGMENT_UID: u32 = 0x6E67;
const CHAPTER_PHYSICAL_EQUIV: u32 = 0x63C3;

const SEGMENT_UID: u32 = 0x73A4;
const SEGMENT_FILE_NAME: u32 = 0x7384;
const NEXT_UID: u32 = 0x3E_B923;
const SEGMENT_FAMILY: u32 = 0x4444;
const CHAPTER_TRANSLATE: u32 = 0x6924;

const TAG_EDITION_UID: u32 = 0x63C9;
const TAG_CHAPTER_UID: u32 = 0x63C4;
const TAG_ATTACHMENT_UID: u32 = 0x63C6;

const MS: u64 = 1_000_000;

/// Larger than what is copied at once.
fn cover() -> Vec<u8> {
    (0..150_000u32).map(|index| (index * 7 % 251) as u8).collect()
}

fn attached_file(uid: u64, name: &[u8], data: &[u8]) -> Vec<u8> {
    let content = [
        element(FILE_NAME, name),
        element(FILE_MEDIA_TYPE, b"image/png"),
        uint(FILE_UID, uid),
        element(FILE_REFERRAL, b"?"),
        element(FILE_DATA, data),
    ];
    element(ATTACHED_FILE, &content.concat())
}

fn attachments(font: &[u8]) -> Vec<u8> {
    let files = [
        attached_file(77, b"font.ttf", font),
        attached_file(78, b"cover.png", &cover()),
    ];
    element(ATTACHMENTS, &files.concat())
}

/// A chapter with its times in milliseconds.
fn chapter(uid: u64, start: u64, end: Option<u64>, others: &[Vec<u8>]) -> Vec<u8> {
    let end = end.map(|end| uint(CHAPTER_TIME_END, end * MS)).unwrap_or_default();
    let content = [
        uint(CHAPTER_UID, uid),
        uint(CHAPTER_TIME_START, start * MS),
        end,
        others.concat(),
    ];
    element(CHAPTER_ATOM, &content.concat())
}

/// Two lists. The second one leaves out parts, and has a chapter of another file, and one that says that it is in this one.
fn chapters() -> Vec<u8> {
    let first = [
        uint(EDITION_UID, 10),
        uint(EDITION_FLAG_DEFAULT, 1),
        element(EDITION_DISPLAY, b"name"),
        chapter(
            1,
            0,
            Some(2_000),
            &[
                chapter(2, 0, None, &[uint(CHAPTER_PHYSICAL_EQUIV, 60)]),
                chapter(3, 1_000, None, &[]),
            ],
        ),
        chapter(4, 2_000, None, &[uint(CHAPTER_FLAG_HIDDEN, 1)]),
    ];
    let second = [
        uint(EDITION_UID, 20),
        uint(EDITION_FLAG_HIDDEN, 1),
        uint(EDITION_FLAG_ORDERED, 1),
        chapter(5, 3_000, Some(3_500), &[element(CHAPTER_SEGMENT_UID, &[1; 16])]),
        chapter(6, 500, Some(1_500), &[uint(CHAPTER_FLAG_ENABLED, 0)]),
        chapter(7, 100, Some(200), &[element(CHAPTER_SEGMENT_UID, &[9; 16])]),
    ];
    let lists = [&first[..], &second[..]].map(|list| element(EDITION_ENTRY, &list.concat()));
    element(CHAPTERS, &lists.concat())
}

fn tags() -> Vec<u8> {
    let tag = |target: u32, uid: u64, name: &[u8]| {
        element(
            TAG,
            &[element(TARGETS, &uint(target, uid)), simple_tag(name, b"value")].concat(),
        )
    };
    let tags = [
        tag(TAG_EDITION_UID, 20, b"LIST"),
        tag(TAG_ATTACHMENT_UID, 77, b"FILE"),
        tag(TAG_CHAPTER_UID, 3, b"INSIDE"),
    ];
    element(TAGS, &tags.concat())
}

/// Four seconds with a key frame each second, and with the elements that come after the tracks.
fn file_with(others: &[Vec<u8>]) -> Input {
    let size = element(VIDEO, &[uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat());
    let settings = [size, uint(ATTACHMENT_LINK, 77)].concat();
    let clusters = (0u8..4).map(|second| {
        let to_block = |tenth: u8| {
            let flags = if tenth == 0 { KEYFRAME } else { DELTA };
            block(1, i16::from(tenth) * 100, flags, &[second, tenth])
        };
        cluster(u64::from(second) * 1000, &(0..10).map(to_block).collect::<Vec<_>>())
    });
    let mut file = Input::new(&[track(1, 1, b"V_MPEG2", &settings)], clusters.collect());
    let info = [
        uint(TIMECODE_SCALE, MS),
        element(SEGMENT_UID, &[1; 16]),
        element(SEGMENT_FILE_NAME, b"first.mkv"),
        element(NEXT_UID, &[2; 16]),
        element(SEGMENT_FAMILY, &[3; 16]),
        element(SEGMENT_FAMILY, &[4; 16]),
        // Too short.
        element(SEGMENT_FAMILY, &[5; 4]),
        element(CHAPTER_TRANSLATE, b"?"),
    ];
    file.info = element(INFO, &info.concat());
    file.tags = others.concat();
    file
}

fn full_file() -> Vec<u8> {
    file_with(&[attachments(b"font"), chapters(), tags()]).encode_as("matroska")
}

fn open(file: &[u8]) -> Reader<Cursor<&[u8]>> {
    Reader::new_complete(Cursor::new(file)).expect("the file is valid")
}

fn output() -> Cursor<Vec<u8>> {
    Cursor::new(Vec::new())
}

fn remux(file: &[u8]) -> Vec<u8> {
    let mut options = RemuxOptions::default();
    options.keep_matroska = true;
    let recording = Recording::parse_with(Cursor::new(file), options).expect("the file is valid");
    recording.remux(output()).expect("the copy is made").into_inner()
}

/// ID, name and content of the attached files.
fn attached(file: &[u8]) -> Vec<(Option<u64>, Vec<u8>, Vec<u8>)> {
    let mut reader = open(file);
    let files = reader.attachments().to_vec();
    let read = |(index, file): (usize, &Attachment)| {
        let mut data = vec![0; usize::try_from(file.size).expect("it is small")];
        let mut len = 0;
        while len < data.len() {
            let count = reader
                .read_attachment(index, len as u64, &mut data[len..])
                .expect("the content");
            assert_ne!(count, 0);
            len += count;
        }
        assert_eq!(file.media_type, b"image/png");
        assert_eq!(file.other_elements, [other(FILE_REFERRAL, b"?")]);
        (file.uid, file.name.clone(), data)
    };
    files.iter().enumerate().map(read).collect()
}

fn other(id: u32, data: &[u8]) -> OtherElement {
    OtherElement {
        id,
        data: data.to_vec(),
    }
}

/// Times of the chapters in milliseconds, with those inside them.
fn times(chapters: &[Chapter]) -> Vec<(u64, Option<u64>)> {
    let to_times = |chapter: &Chapter| {
        let mut all = vec![(chapter.start_ns / MS, chapter.end_ns.map(|end| end / MS))];
        all.extend(times(&chapter.chapters));
        all
    };
    chapters.iter().flat_map(to_times).collect()
}

/// Names and targets.
fn about(header: &SegmentHeader) -> Vec<(Vec<u8>, Vec<TagTarget>)> {
    let to_pair = |tag: &Tag| (tag.simple_tags[0].name.clone(), tag.targets.clone());
    header.tags.iter().map(to_pair).collect()
}

fn check_chapters(header: &SegmentHeader) {
    assert_eq!(header.edition.uid, Some(10));
    assert!(header.edition.is_default && !header.edition.is_hidden && !header.edition.is_ordered);
    assert_eq!(header.edition.other_elements, [other(EDITION_DISPLAY, b"name")]);
    assert_eq!(header.chapters.len(), 2);
    let [inside, _] = header.chapters[0].chapters.as_slice() else {
        panic!("there are two chapters inside the first one");
    };
    assert_eq!(inside.uid, Some(2));
    assert_eq!(inside.other_elements[0].id, CHAPTER_PHYSICAL_EQUIV);
    assert!(!header.chapters[0].is_hidden && header.chapters[1].is_hidden);

    let [list] = header.other_chapters.as_slice() else {
        panic!("there is another list");
    };
    assert_eq!(list.edition.uid, Some(20));
    assert!(!list.edition.is_default && list.edition.is_hidden && list.edition.is_ordered);
    assert!(list.chapters[1].is_disabled && !list.chapters[0].is_disabled);
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn copies_keep_attachments_chapters_and_ids() {
    let file = full_file();
    let reader = open(&file);
    let header = reader.header();
    check_chapters(header);
    assert_eq!(
        times(&header.chapters),
        [(0, Some(2_000)), (0, None), (1_000, None), (2_000, None)]
    );
    assert_eq!(
        header.other_chapters[0].chapters[0].other_elements,
        [other(CHAPTER_SEGMENT_UID, &[1; 16])]
    );
    assert_eq!(
        about(header),
        [
            (b"LIST".to_vec(), vec![TagTarget::Edition(20)]),
            (b"FILE".to_vec(), vec![TagTarget::Attachment(77)]),
            (b"INSIDE".to_vec(), vec![TagTarget::Chapter(3)]),
        ]
    );
    assert_eq!(header.ids.uid, Some([1; 16]));
    assert_eq!(header.ids.name.as_deref(), Some(&b"first.mkv"[..]));
    assert_eq!(header.ids.next_uid, Some([2; 16]));
    assert_eq!(header.ids.previous_uid, None);
    assert_eq!(header.ids.families, [[3; 16], [4; 16]]);
    assert_eq!(header.other_elements, [other(CHAPTER_TRANSLATE, b"?")]);
    let expected = [
        (Some(77), b"font.ttf".to_vec(), b"font".to_vec()),
        (Some(78), b"cover.png".to_vec(), cover()),
    ];
    assert_eq!(attached(&file), expected);

    let same = |copy: &[u8]| {
        let copy = open(copy);
        let copy = copy.header();
        assert_eq!(copy.ids, header.ids);
        assert_eq!(copy.other_elements, header.other_elements);
        assert_eq!(copy.chapters, header.chapters);
        assert_eq!(about(copy), about(header));
    };
    let copy = remux(&file);
    same(&copy);
    assert_eq!(open(&copy).header().other_chapters, header.other_chapters);
    assert_eq!(attached(&copy), expected);
    let mut recovery = Recovery::new_complete(Cursor::new(&file)).expect("the file is valid");
    let repaired = recovery.repair(output()).expect("the copy is made").0.into_inner();
    same(&repaired);
    assert_eq!(attached(&repaired), expected);

    // Players find them without reading the whole file.
    let positions = File::read(copy.clone());
    let entries = positions.payloads(&[SEEK_HEAD, SEEK, SEEK_ID]);
    assert!(entries.contains(&&ATTACHMENTS.to_be_bytes()[..]));
    for entry in positions.all(&[SEEK_HEAD, SEEK]) {
        let [id, position] = entry.children.as_slice() else {
            panic!("an entry has two elements");
        };
        assert_eq!((id.id, position.id), (SEEK_ID, SEEK_POSITION));
        let start = usize::try_from(positions.uint(position)).expect("the file is small");
        let start = positions.segment().payload.start + start;
        assert!(copy[start..].starts_with(positions.payload(id)));
    }
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn attachments_after_the_frames_are_copied() {
    let mut file = file_with(&[]);
    file.trailer = [attachments(b"font"), chapters(), tags()].concat();
    let copy = remux(&file.encode_as("matroska"));
    assert_eq!(attached(&copy).len(), 2);
    check_chapters(open(&copy).header());

    // The last one is not complete.
    file.trailer.clear();
    let attachments = attachments(b"font");
    let mut cut_short = file.live().encode_as("matroska");
    cut_short.extend(&attachments[..attachments.len() - 1]);
    let copy = remux(&cut_short);
    assert!(attached(&copy).len() <= 1);
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn a_part_has_its_chapters() {
    let file = full_file();
    let (copy, _) = cut(&mut open(&file), 1_000 * MS, Some(3_200 * MS), output()).expect("the copy is made");
    let copy = copy.into_inner();
    let reader = open(&copy);
    let header = reader.header();
    assert_eq!(header.edition.uid, Some(10));
    assert!(header.other_chapters[0].edition.is_ordered);
    // The chapter inside that ends with the start of the next one is not in the part.
    assert_eq!(times(&header.chapters), [(0, Some(1_000)), (0, None), (1_000, None)]);
    // The order stays. The first one says that it is in this file, which has another ID now.
    assert_eq!(
        times(&header.other_chapters[0].chapters),
        [(2_000, Some(2_200)), (0, Some(500))]
    );
    assert_eq!(header.other_chapters[0].chapters[0].other_elements, []);
    assert_eq!(header.ids.uid, None);
    assert_eq!(header.ids.next_uid, None);
    assert_eq!(header.ids.families.len(), 2);
    assert_eq!(about(header).len(), 3);
    assert_eq!(attached(&copy).len(), 2);

    // Nothing of the second list, nor of the chapter of the tag.
    let (copy, _) = cut(&mut open(&file), 2_000 * MS, Some(2_900 * MS), output()).expect("the copy is made");
    let copy = copy.into_inner();
    let reader = open(&copy);
    assert_eq!(times(&reader.header().chapters), [(0, None)]);
    assert_eq!(reader.header().other_chapters, []);
    assert_eq!(
        about(reader.header()),
        [(b"FILE".to_vec(), vec![TagTarget::Attachment(77)])]
    );
}

#[test]
fn large_attachments_do_not_make_many_files() {
    let file = full_file();
    for (max_size, count) in [(160_000, 4), (400_000, 1)] {
        let limits = SplitLimits {
            max_size: Some(max_size),
            ..SplitLimits::default()
        };
        let parts = split(&mut open(&file), limits, |_| Ok(output())).expect("the parts are made");
        // Without the files inside, the frames take far less.
        assert!(parts.len() <= count, "{max_size}: {}", parts.len());
    }
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn joined_files_have_each_attachment_once() {
    let first = full_file();
    // Another file with the same ID.
    let second = file_with(&[attachments(b"other"), chapters(), tags()]).encode_as("matroska");
    let (copy, starts) = join(&mut [open(&first), open(&first), open(&second)], output()).expect("the copy is made");
    assert_eq!(starts, [0, 4_000 * MS, 8_000 * MS]);
    let copy = copy.into_inner();
    let files = attached(&copy);
    let names: Vec<_> = files
        .iter()
        .map(|(_, name, data)| (name.as_slice(), data.len()))
        .collect();
    let cover = (&b"cover.png"[..], 150_000);
    assert_eq!(names, [(&b"font.ttf"[..], 4), cover, (b"font.ttf", 5)]);
    let uids: Vec<_> = files.iter().map(|(uid, _, _)| uid.expect("an ID")).collect();
    assert_eq!(uids[..2], [77, 78]);
    assert!(!uids[..2].contains(&uids[2]));

    let reader = open(&copy);
    let header = reader.header();
    assert_eq!(header.chapters.len(), 6);
    assert_eq!(
        times(&header.chapters[2..4]),
        [(4_000, Some(6_000)), (4_000, None), (5_000, None), (6_000, Some(8_000))]
    );
    let [list] = header.other_chapters.as_slice() else {
        panic!("there is another list");
    };
    assert!(list.edition.is_ordered);
    // Those of another file have times of that file.
    let linked = (100, Some(200));
    let expected = [(3_000, Some(3_500)), (500, Some(1_500)), linked, (7_000, Some(7_500))];
    assert_eq!(times(&list.chapters)[..4], expected);
    let targets: Vec<_> = about(header).into_iter().map(|(_, targets)| targets).collect();
    assert!(targets.contains(&vec![TagTarget::Attachment(uids[2])]));
    assert!(targets.contains(&vec![TagTarget::Edition(20)]));

    // A list that is ordered would leave out what follows.
    let plain = file_with(&[]).encode_as("matroska");
    let (copy, _) = join(&mut [open(&first), open(&plain)], output()).expect("the copy is made");
    let copy = copy.into_inner();
    let list = open(&copy).header().other_chapters[0].clone();
    assert!(!list.edition.is_ordered);
    assert_eq!(times(&list.chapters), [(500, Some(1_500)), (3_000, Some(3_500))]);
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn a_new_track_follows_its_attachment() {
    let first = full_file();
    let second = file_with(&[attachments(b"other")]);
    let text = track(2, 0x11, b"S_TEXT/ASS", &uint(ATTACHMENT_LINK, 77));
    let second = Input {
        tracks: element(
            crate::ebml::TRACKS,
            &[File::read(second.encode()).payloads(&[crate::ebml::TRACKS])[0], &text].concat(),
        ),
        ..second
    };
    let second = second.encode_as("matroska");
    let (copy, _) = join(&mut [open(&first), open(&second)], output()).expect("the copy is made");
    let copy = copy.into_inner();
    let uid = attached(&copy)[2].0.expect("an ID");
    assert_ne!(uid, 77);
    let reader = open(&copy);
    let links: Vec<_> = reader
        .header()
        .tracks
        .iter()
        .map(|track| track.other_elements.clone())
        .collect();
    let link = |uid: u64| vec![other(ATTACHMENT_LINK, &uid.to_be_bytes())];
    assert_eq!(links, [link(77), link(uid)]);
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn chapters_move_in_a_shorter_copy() {
    let file = full_file();
    let mut is_active = true;
    let judge = |_: &Track, packet: Packet<'_>| {
        is_active = !(1_000 * MS..3_000 * MS).contains(&packet.frame.timestamp_ns);
        is_active
    };
    let (copy, removed) = shorten(&mut open(&file), output(), 200 * MS, judge).expect("the copy is made");
    assert_eq!(removed.len(), 1);
    let copy = copy.into_inner();
    let to_copy = |time: u64| match time * MS {
        time if time <= removed[0].start_ns => time / MS,
        time if time >= removed[0].end_ns => (time - (removed[0].end_ns - removed[0].start_ns)) / MS,
        _ => removed[0].start_ns / MS,
    };
    let reader = open(&copy);
    let header = reader.header();
    let expected = [
        (0, Some(to_copy(2_000))),
        (0, None),
        (1_000, None),
        (to_copy(2_000), None),
    ];
    assert_eq!(times(&header.chapters), expected);
    let linked = (100, Some(200));
    let expected = [
        (to_copy(3_000), Some(to_copy(3_500))),
        (500, Some(to_copy(1_500))),
        linked,
    ];
    assert_eq!(times(&header.other_chapters[0].chapters), expected);
    assert_eq!(attached(&copy).len(), 2);
}

fn video_header() -> SegmentHeader {
    let mut header = SegmentHeader::new("test");
    header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
        .expect("the track is valid");
    header
}

fn picture(header: &SegmentHeader) -> Frame<'static> {
    Frame {
        track: header.track_number(0).expect("a track"),
        timestamp_ns: 0,
        is_keyframe: true,
        discard_padding_ns: None,
        data: b"key",
    }
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn webm_files_never_have_what_only_matroska_allows() {
    let mut header = video_header();
    let new_chapter = |uid: u64, start_ms: u64| {
        let mut chapter = Chapter::new(start_ms * MS, "Title");
        chapter.uid = Some(uid);
        chapter.titles[0].language = Some(b"eng".to_vec());
        chapter
    };
    let mut first = new_chapter(1, 0);
    first.is_disabled = true;
    first.chapters = vec![new_chapter(2, 5)];
    first.other_elements = vec![other(CHAPTER_PHYSICAL_EQUIV, &[60])];
    let mut hidden = new_chapter(3, 7);
    hidden.is_hidden = true;
    header.chapters = vec![first, hidden];
    header.edition.uid = Some(10);
    header.edition.is_ordered = true;
    header.other_chapters = vec![ChapterList::new(Edition::default(), vec![Chapter::new(0, "Other")])];
    header.ids.uid = Some([1; 16]);
    header.other_elements = vec![other(CHAPTER_TRANSLATE, b"?")];
    let write = |header: &SegmentHeader| {
        let mut muxer = Muxer::new_seekable(output(), header.clone()).expect("the header is valid");
        let result = muxer.write_attachments(&[Attachment::new("a.txt", "text/plain", 3)], |_, _, buffer| {
            buffer.copy_from_slice(b"abc");
            Ok(3)
        });
        assert_eq!(result.is_ok(), header.is_matroska);
        muxer.write_frame(picture(header)).expect("the frame is valid");
        muxer.finalize().expect("the file is complete").into_inner()
    };
    let webm = write(&header);
    let elements = File::read(webm);
    let chapters = elements.all(&[CHAPTERS, EDITION_ENTRY]);
    assert_eq!(chapters.len(), 1);
    assert!(chapters[0].children.iter().all(|child| child.id == CHAPTER_ATOM));
    let allowed = [CHAPTER_UID, CHAPTER_TIME_START, crate::ebml::CHAPTER_DISPLAY];
    let atoms = elements.all(&[CHAPTERS, EDITION_ENTRY, CHAPTER_ATOM]);
    assert_eq!(atoms.len(), 2);
    for child in atoms.iter().flat_map(|atom| &atom.children) {
        assert!(allowed.contains(&child.id), "{:X}", child.id);
    }
    assert!(elements.payloads(&[INFO, SEGMENT_UID]).is_empty());
    assert!(elements.payloads(&[INFO, CHAPTER_TRANSLATE]).is_empty());
    assert!(elements.all(&[ATTACHMENTS]).is_empty());

    header.is_matroska = true;
    let matroska = write(&header);
    let reader = open(&matroska);
    assert_eq!(reader.header().chapters, header.chapters);
    assert_eq!(reader.header().edition, header.edition);
    assert_eq!(reader.header().other_chapters.len(), 1);
    assert_eq!(reader.header().ids, header.ids);
    assert_eq!(reader.attachments()[0].size, 3);
    assert!(reader.attachments()[0].uid.is_some());
    // The normal reader gives the chapters as in a WebM file.
    let normal = Reader::new(Cursor::new(&matroska[..])).expect("the file is valid");
    assert_eq!(times(&normal.header().chapters), [(0, None), (5, None)]);
}

#[test]
fn attachments_are_checked() {
    let mut header = video_header();
    header.is_matroska = true;
    let file = [Attachment::new("a.txt", "text/plain", 3)];
    let read = |_: usize, _: u64, buffer: &mut [u8]| {
        buffer[0] = b'a';
        Ok(1)
    };
    let mut muxer = Muxer::new_seekable(output(), header.clone()).expect("the header is valid");
    muxer.write_attachments(&[], read).expect("there is nothing to write");
    muxer
        .write_attachments(&file, read)
        .expect("the content is written in pieces");
    let again = muxer.write_attachments(&file, read);
    assert!(matches!(again, Err(RemuxError::Mux(_))), "{again:?}");
    muxer.write_frame(picture(&header)).expect("the frame is valid");
    let bytes = muxer.finalize().expect("the file is complete").into_inner();
    let mut content = [0; 4];
    assert_eq!(
        open(&bytes).read_attachment(0, 0, &mut content).expect("the content"),
        3
    );
    assert_eq!(&content, b"aaa\0");

    // The content is too short.
    let mut muxer = Muxer::new_seekable(output(), header.clone()).expect("the header is valid");
    let result = muxer.write_attachments(&file, |_, offset, _| Ok(usize::from(offset == 0)));
    assert!(
        matches!(result, Err(RemuxError::Parse(ParseError::Truncated { .. }))),
        "{result:?}"
    );
    assert!(muxer.write_frame(picture(&header)).is_err());

    let mut copy = CopyWriter::new(output(), header).expect("the header is valid");
    copy.write_attachments(&file, read)
        .expect("the content is written in pieces");

    let huge = [Attachment::new("a", "b", u64::MAX), Attachment::new("a", "b", u64::MAX)];
    let mut header = video_header();
    header.is_matroska = true;
    let mut muxer = Muxer::new_seekable(output(), header).expect("the header is valid");
    assert!(muxer.write_attachments(&huge, read).is_err());
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn chapters_far_inside_others_are_left_out() {
    let mut inside = chapter(1, 0, None, &[]);
    for _ in 0..40 {
        inside = chapter(1, 0, None, &[inside]);
    }
    let file = file_with(&[element(CHAPTERS, &element(EDITION_ENTRY, &inside))]).encode_as("matroska");
    let count = times(&open(&file).header().chapters).len();
    assert_eq!(count, 8);
    assert_eq!(times(&open(&remux(&file)).header().chapters).len(), count);
}

#[test]
fn a_growing_file_keeps_its_details() {
    let file = full_file();
    let mut reader = open(&file);
    let header = reader.header().clone();
    reader.refresh().expect("the file is valid");
    assert_eq!(*reader.header(), header);

    let webm = detailed_recording().encode();
    let reader = open(&webm);
    assert_eq!(reader.header().other_chapters, []);
    assert!(reader.attachments().is_empty());
}
