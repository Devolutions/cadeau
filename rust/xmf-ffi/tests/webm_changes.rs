//! Changes the texts and the attached files of WebM and Matroska files as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::CStr;
use core::mem::{size_of, zeroed};
use core::ptr;
use std::ffi::CString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::{env, process};

use xmf_ffi::*;
use xmf_webm::{Chapter, CodecId, Dimensions, Frame, Muxer, Reader, SegmentHeader, SimpleTag, Tag, TagTarget, Track};

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;
const ERROR_NO_ROOM: i32 = -1023;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-changes-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }

    /// Writes one picture, with a title, a chapter, and two tags: about the file, and about the track.
    fn write(&self, name: &str, is_matroska: bool) -> CString {
        let mut header = SegmentHeader::new("tests");
        header.is_matroska = is_matroska;
        header.title = Some(b"old".to_vec());
        header.chapters = vec![Chapter::new(0, "old")];
        let video = header
            .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
            .unwrap();
        let mut about_track = Tag::new("ARTIST", "track");
        about_track.targets = vec![TagTarget::Track(video)];
        header.tags = vec![Tag::new("ARTIST", "old"), Tag::new("COMMENT", "old"), about_track];
        let mut muxer = Muxer::new_seekable(File::create(self.0.join(name)).unwrap(), header).unwrap();
        muxer
            .write_frame(Frame {
                track: video,
                timestamp_ns: 0,
                is_keyframe: true,
                discard_padding_ns: None,
                data: &[7; 100],
            })
            .unwrap();
        muxer.finalize().unwrap();
        self.path(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tag(track: u32, name: &CStr, value: &CStr) -> XmfWebMTag {
    let mut tag: XmfWebMTag = unsafe { zeroed() };
    tag.struct_size = u32::try_from(size_of::<XmfWebMTag>()).unwrap();
    tag.track = track;
    tag.name = name.as_ptr();
    tag.value = value.as_ptr();
    tag
}

fn chapter(start: u64, title: &CStr) -> XmfWebMChapter {
    let mut chapter: XmfWebMChapter = unsafe { zeroed() };
    chapter.struct_size = u32::try_from(size_of::<XmfWebMChapter>()).unwrap();
    chapter.start = start;
    chapter.title = title.as_ptr();
    chapter
}

fn attachment(name: &CStr) -> XmfWebMAttachment {
    let mut attachment: XmfWebMAttachment = unsafe { zeroed() };
    attachment.struct_size = u32::try_from(size_of::<XmfWebMAttachment>()).unwrap();
    attachment.name = name.as_ptr();
    attachment
}

fn open(path: &Path) -> Reader<File> {
    Reader::new_complete(File::open(path).unwrap()).unwrap()
}

/// Name, value, and whether it is about the whole file.
fn tags(header: &SegmentHeader) -> Vec<(String, String, bool)> {
    let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
    let to_row = |tag: &Tag, simple: &SimpleTag| (text(&simple.name), text(&simple.value), tag.targets.is_empty());
    let rows = |tag: &Tag| {
        tag.simple_tags
            .iter()
            .map(|simple| to_row(tag, simple))
            .collect::<Vec<_>>()
    };
    header.tags.iter().flat_map(rows).collect()
}

fn row(name: &str, value: &str, is_about_file: bool) -> (String, String, bool) {
    (name.to_owned(), value.to_owned(), is_about_file)
}

#[test]
fn texts_change() {
    let dir = TempDir::new("texts");
    let changes = XmfWebMChanges_New();
    unsafe {
        assert_eq!(XmfWebMChanges_SetTitle(changes, c"new é".as_ptr()), 0);
        assert_eq!(XmfWebMChanges_AddTag(changes, &tag(0, c"ARTIST", c"new")), 0);
        assert_eq!(XmfWebMChanges_RemoveTags(changes, c"ARTIST".as_ptr()), 0);
        assert_eq!(XmfWebMChanges_AddChapter(changes, &chapter(5, c"new")), 0);
        assert_eq!(XmfWebMChanges_RemoveChapters(changes), 0);
    }
    for (name, is_matroska) in [("a.webm", false), ("b.mkv", true)] {
        let path = dir.write(name, is_matroska);
        assert_eq!(unsafe { XmfWebMChanges_Apply(changes, path.as_ptr()) }, 0, "{name}");
        let mut reader = open(&dir.0.join(name));
        let header = reader.header().clone();
        assert_eq!(header.title.as_deref(), Some("new é".as_bytes()));
        let expected = [
            row("COMMENT", "old", true),
            row("ARTIST", "track", false),
            row("ARTIST", "new", true),
        ];
        assert_eq!(tags(&header), expected, "{name}");
        assert_eq!(header.chapters.len(), 1);
        assert_eq!(header.chapters[0].titles[0].text, b"new");
        assert_eq!(header.chapters[0].start_ns, 5);
        assert_eq!(reader.next_frame().unwrap().unwrap().frame.data, [7; 100]);
    }
    unsafe { XmfWebMChanges_Free(changes) };

    let changes = XmfWebMChanges_New();
    let path = dir.path("a.webm");
    unsafe {
        assert_eq!(XmfWebMChanges_Apply(changes, path.as_ptr()), 0);
        assert_eq!(XmfWebMChanges_SetTitle(changes, ptr::null()), 0);
        assert_eq!(XmfWebMChanges_RemoveTags(changes, ptr::null()), 0);
        assert_eq!(XmfWebMChanges_RemoveChapters(changes), 0);
        assert_eq!(XmfWebMChanges_Apply(changes, path.as_ptr()), 0);
        XmfWebMChanges_Free(changes);
    }
    let reader = open(&dir.0.join("a.webm"));
    let header = reader.header();
    assert!(header.title.is_none() && header.tags.is_empty() && header.chapters.is_empty());
}

#[test]
fn files_are_attached() {
    let dir = TempDir::new("files");
    let path = dir.write("a.mkv", true);
    for name in ["one", "two", "three"] {
        fs::write(dir.0.join(name), name).unwrap();
        let (changes, content) = (XmfWebMChanges_New(), dir.path(name));
        let name = CString::new(format!("{name}.txt")).unwrap();
        unsafe {
            assert_eq!(
                XmfWebMChanges_AddAttachment(changes, &attachment(&name), content.as_ptr()),
                0
            );
            assert_eq!(XmfWebMChanges_Apply(changes, path.as_ptr()), 0);
            XmfWebMChanges_Free(changes);
        }
    }
    let list = || {
        let reader = open(&dir.0.join("a.mkv"));
        let to_row = |file: &xmf_webm::Attachment| {
            assert_eq!(file.media_type, b"application/octet-stream");
            (String::from_utf8(file.name.clone()).unwrap(), file.size)
        };
        reader.attachments().iter().map(to_row).collect::<Vec<_>>()
    };
    let expected = [
        ("one.txt".to_owned(), 3),
        ("two.txt".to_owned(), 3),
        ("three.txt".to_owned(), 5),
    ];
    assert_eq!(list(), expected);

    // The numbers are those of the C reader.
    let mut error = 0;
    let reader = unsafe { XmfWebMReader_Open(path.as_ptr(), &mut error) };
    let mut info = attachment(c"");
    assert_eq!(unsafe { XmfWebMReader_GetAttachment(reader, 2, &mut info) }, 0);
    assert_eq!(unsafe { CStr::from_ptr(info.name) }, c"three.txt");
    unsafe { XmfWebMReader_Close(reader) };

    let changes = XmfWebMChanges_New();
    unsafe {
        assert_eq!(XmfWebMChanges_RemoveAttachment(changes, 0), 0);
        assert_eq!(XmfWebMChanges_RemoveAttachment(changes, 2), 0);
        assert_eq!(XmfWebMChanges_Apply(changes, path.as_ptr()), 0);
        assert_eq!(list(), expected[1..2]);
        // There is no third one any more.
        assert_eq!(XmfWebMChanges_Apply(changes, path.as_ptr()), ERROR_ARGUMENT);
        XmfWebMChanges_Free(changes);
    }
    assert_eq!(list(), expected[1..2]);
}

#[test]
fn a_file_that_cannot_change_stays_the_same() {
    let dir = TempDir::new("errors");
    let path = dir.write("a.webm", false);
    let content = fs::read(dir.0.join("a.webm")).unwrap();
    let apply = |changes, path: &CStr| {
        let result = unsafe { XmfWebMChanges_Apply(changes, path.as_ptr()) };
        unsafe { XmfWebMChanges_Free(changes) };
        assert_eq!(fs::read(dir.0.join("a.webm")).unwrap(), content);
        result
    };
    let with_title = |title: &str| {
        let (changes, title) = (XmfWebMChanges_New(), CString::new(title).unwrap());
        assert_eq!(unsafe { XmfWebMChanges_SetTitle(changes, title.as_ptr()) }, 0);
        changes
    };
    assert_eq!(apply(with_title(&"long".repeat(1000)), &path), ERROR_NO_ROOM);
    assert_eq!(apply(with_title("a"), &dir.path("absent.webm")), ERROR_OPEN);
    assert!(!dir.0.join("absent.webm").exists());
    assert_eq!(apply(with_title("a"), &dir.path("")), ERROR_OPEN);
    fs::write(dir.0.join("text"), "text").unwrap();
    assert_eq!(apply(with_title("a"), &dir.path("text")), ERROR_INVALID_FILE);
    for (name, expected) in [("text", ERROR_ARGUMENT), ("absent", ERROR_OPEN)] {
        let (changes, file) = (XmfWebMChanges_New(), dir.path(name));
        let result = unsafe { XmfWebMChanges_AddAttachment(changes, &attachment(c"a"), file.as_ptr()) };
        assert_eq!(result, 0);
        assert_eq!(apply(changes, &path), expected, "{name}");
    }
}

#[test]
fn wrong_arguments_are_refused() {
    let (none, null) = (ptr::null_mut(), ptr::null());
    let changes = XmfWebMChanges_New();
    let (name, file) = (attachment(c""), c"file".as_ptr());
    let mut small = tag(0, c"A", c"b");
    small.struct_size = 8;
    let results = unsafe {
        [
            XmfWebMChanges_SetTitle(none, file),
            XmfWebMChanges_SetTitle(changes, c"\xff".as_ptr()),
            XmfWebMChanges_RemoveTags(changes, c"".as_ptr()),
            XmfWebMChanges_AddTag(changes, ptr::null()),
            XmfWebMChanges_AddTag(changes, &small),
            XmfWebMChanges_AddTag(changes, &tag(1, c"A", c"b")),
            XmfWebMChanges_AddTag(changes, &tag(0, c"A", c"")),
            XmfWebMChanges_AddTag(changes, &tag(0, c"", c"b")),
            XmfWebMChanges_AddChapter(changes, ptr::null()),
            XmfWebMChanges_RemoveChapters(none),
            XmfWebMChanges_RemoveAttachment(none, 0),
            XmfWebMChanges_AddAttachment(changes, ptr::null(), file),
            XmfWebMChanges_AddAttachment(changes, &name, file),
            XmfWebMChanges_AddAttachment(changes, &attachment(c"a"), null),
            XmfWebMChanges_Apply(changes, null),
            XmfWebMChanges_Apply(none, file),
        ]
    };
    assert_eq!(results, [ERROR_ARGUMENT; 16]);
    unsafe {
        XmfWebMChanges_Free(changes);
        XmfWebMChanges_Free(none);
    }
}
