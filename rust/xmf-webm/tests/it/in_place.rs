//! Tests of the changes that do not copy the file.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::fs;
use std::io::{self, Cursor, Read};

use xmf_webm::{
    check_event_list, Attachment, ChangeError, Changes, Chapter, ChapterList, CodecId, Dimensions, Edition, Frame,
    Muxer, Reader, SegmentHeader, Tag, TagTarget, TextCue, TextKind, Track,
};

use crate::ebml::{element, uint, File, CLUSTER, CUES, INFO, SEEK, SEEK_HEAD, SEEK_ID, SEEK_POSITION, TRACKS, VOID};
use crate::files::{video_recording, TempDir};

const MS: u64 = 1_000_000;
const CRC_32: u32 = 0xBF;
const TAGS: u32 = 0x1254_C367;
const ATTACHMENTS: u32 = 0x1941_A469;
const MB: usize = 1024 * 1024;

fn recording(change: impl FnOnce(&mut SegmentHeader)) -> Vec<u8> {
    let mut header = SegmentHeader::new("test");
    let video = header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
        .unwrap();
    let events = header.add_track(Track::text(TextKind::Metadata)).unwrap();
    header.has_event_list = true;
    change(&mut header);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for index in 0..40u8 {
        let time = u64::from(index) * 100 * MS;
        let frame = Frame {
            track: video,
            timestamp_ns: time,
            is_keyframe: index % 10 == 0,
            data: &[index; 50],
            discard_padding_ns: None,
        };
        muxer.write_frame(frame).unwrap();
        if index % 7 == 0 {
            let text = format!("event {index}");
            muxer
                .write_text(events, time, Some(50 * MS), &TextCue::new(&text))
                .unwrap();
        }
    }
    muxer.finalize().unwrap().into_inner()
}

/// Chapter with the language that readers give.
fn chapter(start_ns: u64, title: &str) -> Chapter {
    let mut chapter = Chapter::new(start_ns, title);
    chapter.titles[0].language = Some(b"eng".to_vec());
    chapter
}

fn film() -> Vec<u8> {
    recording(|header| header.is_matroska = true)
}

/// Checks that everything is where the file says.
fn check(before: &[u8], after: &[u8]) {
    let (before, after) = (File::read(before.to_vec()), File::read(after.to_vec()));
    assert_eq!(after.root.len(), before.root.len());
    assert_eq!(after.cluster_positions(), before.cluster_positions());
    assert_eq!(after.frames(), before.frames());
    assert_eq!(after.payloads(&[CUES]), before.payloads(&[CUES]));
    assert_eq!(after.payloads(&[TRACKS]), before.payloads(&[TRACKS]));

    let segment = after.segment();
    let origin = segment.payload.start;
    let seek_heads = after.all(&[SEEK_HEAD]);
    assert_eq!(seek_heads.len(), 1);
    let listed: Vec<_> = seek_heads[0]
        .children
        .iter()
        .filter(|entry| entry.id == SEEK)
        .map(|entry| {
            let value = |id| after.uint(entry.children.iter().find(|child| child.id == id).unwrap());
            let (id, position) = (value(SEEK_ID), usize::try_from(value(SEEK_POSITION)).unwrap());
            let mut targets = segment.children.iter();
            let target = targets.find(|child| child.offset == origin + position).unwrap();
            assert_eq!(u64::from(target.id), id);
            position + origin
        })
        .collect();
    let first_cluster = after.all(&[CLUSTER])[0].offset;
    for child in &segment.children {
        let needs_entry = child.offset > first_cluster && !matches!(child.id, CLUSTER | VOID);
        assert!(!needs_entry || listed.contains(&child.offset), "{:x}", child.id);
    }

    let list = check_event_list(Cursor::new(&after.bytes)).unwrap();
    assert_eq!(list, check_event_list(Cursor::new(&before.bytes)).unwrap());
}

fn apply<'a>(file: &mut Vec<u8>, change: impl FnOnce(&mut Changes<'a>)) -> Result<(), ChangeError> {
    let before = file.clone();
    let mut changes = Changes::new();
    change(&mut changes);
    let mut output = Cursor::new(before.clone());
    let result = changes.apply(&mut output);
    *file = output.into_inner();
    match &result {
        Ok(()) => check(&before, file),
        Err(_) => assert!(before == *file, "a file that cannot be changed stays the same"),
    }
    result
}

fn open(file: &[u8]) -> Reader<Cursor<&[u8]>> {
    Reader::new_complete(Cursor::new(file)).unwrap()
}

fn content(file: &[u8], index: usize) -> Vec<u8> {
    let mut reader = open(file);
    let mut bytes = vec![0; usize::try_from(reader.attachments()[index].size).unwrap()];
    let mut offset = 0;
    while offset < bytes.len() {
        offset += reader
            .read_attachment(index, offset as u64, &mut bytes[offset..])
            .unwrap();
    }
    bytes
}

fn contains(file: &[u8], text: &[u8]) -> bool {
    file.windows(text.len()).any(|bytes| bytes == text)
}

#[test]
fn a_title_is_added_changed_and_removed() {
    let mut file = recording(|_| {});
    for title in ["A title", "Short", "A longer title, with é", ""] {
        apply(&mut file, |changes| changes.set_title(title)).unwrap();
        let expected = Some(title.as_bytes()).filter(|title| !title.is_empty());
        assert_eq!(open(&file).header().title.as_deref(), expected);
    }
    assert!(!contains(&file, b"longer"), "what is removed is erased");
    // The room that the muxer keeps for the seek head is not endless.
    let error = apply(&mut file, |changes| changes.set_title(&"a".repeat(200))).unwrap_err();
    assert!(matches!(error, ChangeError::NoRoom));
}

#[test]
fn matroska_files_take_any_title() {
    let mut file = film();
    let title = "a".repeat(5000);
    for _ in 0..8 {
        apply(&mut file, |changes| changes.set_title(&title)).unwrap();
        assert_eq!(open(&file).header().title.as_deref(), Some(title.as_bytes()));
        apply(&mut file, |changes| changes.set_tags(vec![Tag::new("A", "B")])).unwrap();
    }
    // The title, and room to save the old one, which is used again and again.
    assert!(file.len() < film().len() + 3 * title.len());
    // Only the seek head tells where the title is.
    let parsed = File::read(file.clone());
    assert!(parsed.all(&[INFO])[0].offset > parsed.all(&[CLUSTER])[0].offset);
    let lost = [
        &file[..parsed.all(&[SEEK_HEAD])[0].offset],
        &file[parsed.all(&[SEEK_HEAD])[0].payload.end..],
    ]
    .concat();
    assert!(Reader::new_complete(Cursor::new(lost)).is_err());
    apply(&mut file, |changes| changes.set_title("")).unwrap();
    let parsed = File::read(file);
    assert!(parsed.all(&[INFO])[0].offset < parsed.all(&[CLUSTER])[0].offset);
}

#[test]
fn what_is_before_the_frames_makes_room_for_a_title() {
    let mut file = recording(|header| {
        header.tags.push(Tag::new("ARTIST", &"someone ".repeat(20)));
        header.chapters.push(Chapter::new(0, "Start"));
    });
    let title = "a".repeat(200);
    apply(&mut file, |changes| changes.set_title(&title)).unwrap();
    let header = open(&file).header().clone();
    assert_eq!(header.title, Some(title.into_bytes()));
    assert_eq!(header.tags, [Tag::new("ARTIST", &"someone ".repeat(20))]);
    assert_eq!(header.chapters[0].titles, chapter(0, "Start").titles);
}

#[test]
fn tags_and_chapters_are_replaced() {
    for is_matroska in [false, true] {
        let mut file = recording(|header| {
            header.is_matroska = is_matroska;
            header.tags.push(Tag::new("OLD", "old value"));
        });
        let number = open(&file).header().track_number(0).unwrap();
        for count in [1, 30, 3, 0, 300] {
            let mut tags: Vec<_> = (0..count)
                .map(|index| Tag::new("NUMBER", &format!("{index} of {count}")))
                .collect();
            for tag in &mut tags {
                tag.targets.push(TagTarget::Track(number));
            }
            let chapters: Vec<_> = (0..count)
                .map(|index| chapter(index * MS, &format!("Chapter {index}")))
                .collect();
            let list = ChapterList::new(Edition::default(), chapters);
            apply(&mut file, |changes| {
                changes.set_tags(tags.clone());
                changes.set_chapters(vec![list.clone()]);
            })
            .unwrap();
            let header = open(&file).header().clone();
            assert_eq!(header.tags, tags);
            let names = |chapters: &[Chapter]| -> Vec<_> {
                let titles = chapters
                    .iter()
                    .map(|chapter| (chapter.start_ns, chapter.titles.clone()));
                titles.collect()
            };
            assert_eq!(names(&header.chapters), names(&list.chapters));
        }
        assert!(!contains(&file, b"old value"));
    }
}

#[test]
fn files_are_attached_and_removed() {
    let dir = TempDir::new("in-place");
    let path = dir.join("film.mkv");
    let original = film();
    fs::write(&path, &original).unwrap();
    // The last one is too large for the memory.
    let contents = [b"cover".to_vec(), vec![1; 300_000], vec![2; 17 * MB]];
    for (index, data) in contents.iter().enumerate() {
        let mut changes = Changes::new();
        let name = format!("{index}.bin");
        let attachment = Attachment::new(&name, "application/octet-stream", data.len() as u64);
        changes.add_attachment(attachment, &data[..]);
        changes.apply_to_file(&path).unwrap();
        let file = fs::read(&path).unwrap();
        check(&original, &file);
        assert_eq!(open(&file).attachments().len(), index + 1);
        for (index, data) in contents[..=index].iter().enumerate() {
            assert!(content(&file, index) == *data);
        }
    }

    // A failure leaves nothing.
    let len = fs::metadata(&path).unwrap().len();
    let mut changes = Changes::new();
    let size = 20 * MB as u64;
    changes.add_attachment(Attachment::new("a", "b", size), io::repeat(3).take(size - 1));
    let error = changes.apply_to_file(&path).unwrap_err();
    assert!(matches!(error, ChangeError::Attachment(_)), "{error}");
    assert_eq!(fs::metadata(&path).unwrap().len(), len);

    let mut changes = Changes::new();
    changes.remove_attachment(1);
    changes.remove_attachment(2);
    changes.apply_to_file(&path).unwrap();
    let file = fs::read(&path).unwrap();
    check(&original, &file);
    assert_eq!(open(&file).attachments().len(), 1);
    assert_eq!(content(&file, 0), b"cover");

    let mut changes = Changes::new();
    changes.remove_attachment(0);
    changes.apply_to_file(&path).unwrap();
    let file = fs::read(&path).unwrap();
    check(&original, &file);
    assert!(open(&file).attachments().is_empty());
    assert!(
        file.len() < original.len() + 100,
        "the free space at the end is given back"
    );
}

#[test]
fn many_changes_give_what_the_last_ones_ask() {
    let files = [
        film(),
        recording(|_| {}),
        recording(|header| header.cues_room = Some(4000)),
        recording(|header| {
            header.is_matroska = true;
            header.title = Some(b"First".to_vec());
            header.tags.push(Tag::new("A", "B"));
            header.chapters.push(Chapter::new(0, "Start"));
        }),
    ];
    for (mut state, mut file) in (1u64..).zip(files) {
        let original = file.clone();
        let mut random = |limit: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % limit
        };
        let is_matroska = open(&file).is_matroska();
        let mut expected = open(&file).header().clone();
        let mut attached: Vec<Vec<u8>> = Vec::new();
        let mut refused = 0;
        for _ in 0..150 {
            let size = usize::try_from(random(8) * random(60)).unwrap();
            let text = "x".repeat(size);
            let kind = random(if is_matroska { 5 } else { 3 });
            let (mut next, mut next_attached) = (expected.clone(), attached.clone());
            let result = match kind {
                0 => {
                    next.title = Some(text.clone().into_bytes()).filter(|title| !title.is_empty());
                    apply(&mut file, |changes| changes.set_title(&text))
                }
                1 => {
                    next.tags = vec![Tag::new("TEXT", &format!("-{text}")); size % 4];
                    apply(&mut file, |changes| changes.set_tags(next.tags.clone()))
                }
                2 => {
                    let mut chapter = chapter(size as u64 * MS, &format!("-{text}"));
                    chapter.uid = Some(77);
                    next.chapters = vec![chapter; usize::from(size > 20)];
                    let list = ChapterList::new(Edition::default(), next.chapters.clone());
                    apply(&mut file, |changes| changes.set_chapters(vec![list]))
                }
                3 => {
                    next_attached.push(text.clone().into_bytes());
                    let attachment = Attachment::new("a", "b", size as u64);
                    apply(&mut file, |changes| changes.add_attachment(attachment, text.as_bytes()))
                }
                _ if attached.is_empty() => Ok(()),
                _ => {
                    let index = size % attached.len();
                    next_attached.remove(index);
                    apply(&mut file, |changes| changes.remove_attachment(index))
                }
            };
            match result {
                Ok(()) => (expected, attached) = (next, next_attached),
                // The title and the seek head share the room before the frames.
                Err(ChangeError::NoRoom) => {
                    let title = if kind == 0 { &next.title } else { &expected.title };
                    assert!(!is_matroska && title.as_ref().is_some_and(|title| title.len() > 30));
                    refused += 1;
                }
                Err(error) => panic!("{error}"),
            }
            let header = open(&file).header().clone();
            assert_eq!(header.title, expected.title);
            assert_eq!(header.tags, expected.tags);
            assert_eq!(header.chapters, expected.chapters);
            assert_eq!(open(&file).attachments().len(), attached.len());
            for (index, data) in attached.iter().enumerate() {
                assert_eq!(content(&file, index), *data);
            }
        }
        check(&original, &file);
        assert!(refused < 75, "{refused}");
    }
}

#[test]
fn files_that_cannot_be_changed_are_refused() {
    let title = |changes: &mut Changes<'_>| changes.set_title("A title");
    let refused = |mut file: Vec<u8>, change: &dyn Fn(&mut Changes<'_>)| apply(&mut file, change).unwrap_err();

    let live = video_recording().live().encode();
    assert!(matches!(refused(live, &title), ChangeError::Unfinished));
    assert!(matches!(refused(b"nothing".to_vec(), &title), ChangeError::Parse(_)));

    let no_file = |changes: &mut Changes<'_>| changes.remove_attachment(0);
    assert!(matches!(refused(film(), &no_file), ChangeError::NoAttachment(0)));
    let add = |changes: &mut Changes<'_>| changes.add_attachment(Attachment::new("a", "b", 1), &b"1"[..]);
    assert!(matches!(refused(recording(|_| {}), &add), ChangeError::Header(_)));
    let short = |changes: &mut Changes<'_>| changes.add_attachment(Attachment::new("a", "b", 2), &b"1"[..]);
    assert!(matches!(refused(film(), &short), ChangeError::Attachment(_)));

    // Something after the recording would be lost.
    let mut followed = film();
    followed.extend_from_slice(&element(VOID, b"more"));
    let tags = |changes: &mut Changes<'_>| changes.set_tags(vec![Tag::new("A", &"b".repeat(200))]);
    assert!(matches!(refused(followed, &tags), ChangeError::NoRoom));

    let mut same = film();
    let before = same.clone();
    apply(&mut same, |_| {}).unwrap();
    assert!(before == same);
}

/// Only the seek head tells where such an element is, and the new one would not have it.
#[test]
fn files_with_an_element_inside_another_one_are_refused() {
    // A long title is after the frames, where only the seek head tells where it is.
    let mut damaged = film();
    apply(&mut damaged, |changes| changes.set_title(&"a".repeat(5000))).unwrap();
    let file = File::read(damaged.clone());
    let info = file.all(&[INFO])[0];
    let information = damaged[info.offset..info.payload.end].to_vec();
    // The old element gets an unknown type, and a copy goes in a `Void` element.
    damaged[info.offset + 3] ^= 1;
    damaged.extend(element(VOID, &information));
    let inside = damaged.len() - information.len();

    let origin = file.segment().payload.start;
    let size = (1u64 << 56) | (damaged.len() - origin) as u64;
    damaged[origin - 8..origin].copy_from_slice(&size.to_be_bytes());
    let entries = file.all(&[SEEK_HEAD, SEEK]);
    let value = |entry: &crate::ebml::Element, id| {
        entry
            .children
            .iter()
            .find(|child| child.id == id)
            .unwrap()
            .payload
            .clone()
    };
    let entry = entries
        .iter()
        .find(|entry| file.bytes[value(entry, SEEK_ID)] == INFO.to_be_bytes())
        .unwrap();
    let position = value(entry, SEEK_POSITION);
    let bytes = (inside - origin).to_be_bytes();
    let first = bytes.len() - position.len();
    damaged[position].copy_from_slice(&bytes[first..]);

    assert_eq!(open(&damaged).header().title.as_ref().map(Vec::len), Some(5000));
    for change in [
        &(|changes: &mut Changes<'_>| changes.set_chapters(Vec::new())) as &dyn Fn(&mut Changes<'_>),
        &|changes| changes.set_tags(vec![Tag::new("A", "B")]),
    ] {
        let mut file = damaged.clone();
        let error = apply(&mut file, change).unwrap_err();
        assert!(matches!(error, ChangeError::Parse(_)), "{error}");
    }
}

#[test]
fn checksums_that_would_be_wrong_are_removed() {
    let mut info = element(CRC_32, &[1, 2, 3, 4]);
    info.extend(uint(0x2A_D7B1, 1_000_000));
    info.extend(element(0x7B_A9, b"Old"));
    let original = film();
    let file = File::read(original.clone());
    let segment = file.segment();
    let info_place = file.all(&[INFO])[0];
    let mut payload = element(CRC_32, &[4, 3, 2, 1]);
    payload.extend_from_slice(&original[segment.payload.start..info_place.offset]);
    payload.extend(element(INFO, &info));
    payload.extend_from_slice(&original[info_place.payload.end..]);
    let mut damaged = original[..segment.offset].to_vec();
    damaged.extend(element(segment.id, &payload));

    let mut output = Cursor::new(damaged);
    let mut changes = Changes::new();
    changes.set_title("New");
    changes.apply(&mut output).unwrap();
    let file = File::read(output.into_inner());
    assert!(file.all(&[CRC_32]).is_empty() && file.all(&[INFO, CRC_32]).is_empty());
    assert_eq!(file.payloads(&[INFO, 0x7B_A9]), [b"New"]);
    assert!(file.all(&[TAGS]).is_empty() && file.all(&[ATTACHMENTS]).is_empty());
}
