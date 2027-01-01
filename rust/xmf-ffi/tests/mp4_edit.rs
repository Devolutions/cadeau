//! Copies, cuts, joins and splits MP4 files as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::ffi::c_char;
use core::ptr;
use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::path::PathBuf;
use std::{env, process};

use xmf_ffi::*;
use xmf_mp4::file::Reader;
use xmf_mp4::{AudioTrack, Codec, Frame, MovieHeader, Muxer, VideoTrack};

const SECOND: u64 = 1_000_000_000;

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;
const ERROR_NOTHING: i32 = -1012;
const ERROR_DIFFERENT_VIDEO: i32 = -1013;
const ERROR_DIFFERENT_AUDIO: i32 = -1014;
const ERROR_UNSUPPORTED: i32 = -1018;
const ERROR_TRACK: i32 = -1019;

const OPUS: [u8; 19] = *b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
const OTHER_OPUS: [u8; 19] = *b"OpusHead\x01\x01\x38\x01\x80\xbb\0\0\0\0\0";
/// Key frame of 16x16.
const VP8: [u8; 10] = [0x10, 0, 0, 0x9D, 0x01, 0x2A, 16, 0, 16, 0];
const OPUS_PACKET: [u8; 40] = [0xFC; 40];
/// Key frame of 16x16 in H.264.
const H264: &[u8] = b"\0\0\0\x01\x67\x42\0\x0A\xDD\xE4\0\0\0\x01\x68\xCE\x38\x80\0\0\0\x01\x65\x88\x84\x21\x80";

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-mp4-edit-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }

    /// Writes 10 seconds, with a key frame each second.
    fn write(&self, name: &str, audio: Option<[u8; 19]>) -> CString {
        let mut header = MovieHeader::new(VideoTrack::new(Codec::Vp8));
        header.audio = audio.map(AudioTrack::opus);
        let has_audio = header.audio.is_some();
        let file = File::create(self.0.join(name)).unwrap();
        let mut muxer = Muxer::new_seekable(file, header).unwrap();
        for index in 0..100 {
            let time = index * SECOND / 10;
            let is_keyframe = index % 10 == 0;
            let mut data = VP8;
            data[0] |= u8::from(!is_keyframe);
            muxer.write_frame(Frame::video(time, is_keyframe, &data)).unwrap();
            if has_audio {
                muxer.write_frame(Frame::audio(time, &OPUS_PACKET)).unwrap();
            }
        }
        muxer.finalize_at(10 * SECOND).unwrap();
        self.path(name)
    }

    /// Duration in milliseconds, and number of packets of each track, without those that are not played.
    fn read(&self, name: &str) -> (u64, Vec<usize>) {
        let mut reader = Reader::new(File::open(self.0.join(name)).unwrap()).unwrap();
        let mut counts = vec![0; reader.tracks().len()];
        while let Some(packet) = reader.next_packet().unwrap() {
            counts[packet.track] += usize::from(!packet.is_hidden);
        }
        (reader.duration_ns() / 1_000_000, counts)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn files_and_tracks_are_copied() {
    let dir = TempDir::new("copy");
    let input = dir.write("é.mp4", Some(OPUS));
    let output = dir.path("output.mp4");
    let copy = |layout, tracks: &[u32]| {
        let count = u32::try_from(tracks.len()).unwrap();
        unsafe { XmfMp4_CopyFile(input.as_ptr(), output.as_ptr(), layout, SECOND, tracks.as_ptr(), count) }
    };
    let has = |id: &[u8]| {
        let data = fs::read(dir.0.join("output.mp4")).unwrap();
        data.windows(4).position(|bytes| bytes == id)
    };
    assert_eq!(copy(1, &[]), 0);
    assert_eq!(dir.read("output.mp4"), (10_000, vec![100, 100]));
    assert!(has(b"moov") < has(b"mdat"));
    assert_eq!(copy(2, &[]), 0);
    assert_eq!(dir.read("output.mp4"), (10_000, vec![100, 100]));
    assert!(has(b"moov") > has(b"mdat"));
    assert_eq!(copy(3, &[2]), 0);
    assert_eq!(dir.read("output.mp4").1, [100]);
    assert!(has(b"moof").is_some());

    assert_eq!(copy(1, &[7]), ERROR_NOTHING);
    assert_eq!(copy(0, &[]), ERROR_ARGUMENT);
    assert_eq!(copy(4, &[]), ERROR_ARGUMENT);
    let copy = |input: *const c_char, output: *const c_char, tracks: *const u32, count| unsafe {
        XmfMp4_CopyFile(input, output, 1, 0, tracks, count)
    };
    assert_eq!(copy(input.as_ptr(), output.as_ptr(), ptr::null(), 0), 0);
    assert_eq!(copy(input.as_ptr(), output.as_ptr(), ptr::null(), 1), ERROR_ARGUMENT);
    assert_eq!(copy(ptr::null(), output.as_ptr(), ptr::null(), 0), ERROR_ARGUMENT);
    assert_eq!(copy(input.as_ptr(), ptr::null(), ptr::null(), 0), ERROR_ARGUMENT);
    assert_eq!(copy(input.as_ptr(), input.as_ptr(), ptr::null(), 0), ERROR_OPEN);
}

#[test]
fn files_are_cut() {
    let dir = TempDir::new("cut");
    let input = dir.write("input.mp4", None);
    let output = dir.path("output.mp4");
    let cut = |start, end, flags| {
        let mut real_start = u64::MAX;
        let result = unsafe { XmfMp4_CutFile(input.as_ptr(), output.as_ptr(), start, end, flags, &mut real_start) };
        (result, real_start)
    };
    assert_eq!(cut(3_500_000_000, 5 * SECOND, 0), (0, 3 * SECOND));
    assert_eq!(dir.read("output.mp4"), (2_000, vec![20]));
    assert_eq!(cut(3_500_000_000, 5 * SECOND, 1), (0, 3_500_000_000));
    assert_eq!(dir.read("output.mp4"), (1_500, vec![15]));
    assert_eq!(cut(8 * SECOND, 0, 0), (0, 8 * SECOND));
    assert_eq!(dir.read("output.mp4"), (2_000, vec![20]));
    assert_eq!(cut(3 * SECOND, 2 * SECOND, 0), (ERROR_NOTHING, u64::MAX));
    assert_eq!(cut(0, 0, 2), (ERROR_ARGUMENT, u64::MAX));

    let cut = |input: *const c_char, output: *const c_char| unsafe {
        XmfMp4_CutFile(input, output, 0, 0, 0, ptr::null_mut())
    };
    assert_eq!(cut(input.as_ptr(), output.as_ptr()), 0);
    assert_eq!(cut(ptr::null(), output.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(cut(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
    assert_eq!(cut(input.as_ptr(), input.as_ptr()), ERROR_OPEN);
    assert_eq!(cut(dir.path("missing.mp4").as_ptr(), output.as_ptr()), ERROR_OPEN);
    fs::write(dir.0.join("invalid.mp4"), [0, 0, 0, 2, 1, 1, 1, 1]).unwrap();
    assert_eq!(
        cut(dir.path("invalid.mp4").as_ptr(), output.as_ptr()),
        ERROR_INVALID_FILE
    );
}

#[test]
fn files_are_joined() {
    let dir = TempDir::new("join");
    let first = dir.write("first.mp4", Some(OPUS));
    let audio = dir.write("audio.mp4", Some(OTHER_OPUS));
    let video = dir.path("video.mp4");
    let header = MovieHeader::new(VideoTrack::new(Codec::Vp9));
    let mut muxer = Muxer::new_seekable(File::create(dir.0.join("video.mp4")).unwrap(), header).unwrap();
    // Key frame of 16x16 in 4:2:0.
    let frame = [0x82, 0x49, 0x83, 0x42, 0x00, 0x00, 0xF0, 0x00, 0xF0, 0x00];
    muxer.write_frame(Frame::video(0, true, &frame)).unwrap();
    muxer.finalize_at(SECOND).unwrap();
    let missing = dir.path("missing.mp4");
    let output = dir.path("output.mp4");
    let join = |inputs: &[&CString]| {
        let inputs: Vec<_> = inputs.iter().map(|input| input.as_ptr()).collect();
        let count = u32::try_from(inputs.len()).unwrap();
        let mut starts = vec![u64::MAX; inputs.len()];
        let mut failed = u32::MAX;
        let path = output.as_ptr();
        let result = unsafe { XmfMp4_JoinFiles(inputs.as_ptr(), count, path, starts.as_mut_ptr(), &mut failed) };
        (result, starts, failed)
    };
    assert_eq!(join(&[&first, &first]), (0, vec![0, 10 * SECOND], u32::MAX));
    assert_eq!(dir.read("output.mp4"), (20_000, vec![200, 200]));

    let old = vec![u64::MAX; 2];
    assert_eq!(join(&[&first, &video]), (ERROR_DIFFERENT_VIDEO, old.clone(), 1));
    assert_eq!(join(&[&first, &audio]), (ERROR_DIFFERENT_AUDIO, old.clone(), 1));
    assert_eq!(join(&[&missing, &first]), (ERROR_OPEN, old.clone(), 0));
    assert_eq!(join(&[&first, &output]), (ERROR_OPEN, old, 2));
    assert_eq!(join(&[]), (ERROR_ARGUMENT, vec![], 0));
    let result = unsafe { XmfMp4_JoinFiles(ptr::null(), 1, output.as_ptr(), ptr::null_mut(), ptr::null_mut()) };
    assert_eq!(result, ERROR_ARGUMENT);
}

#[test]
fn files_are_split() {
    let dir = TempDir::new("split");
    let input = dir.write("input.mp4", None);
    let split = |output: &str, max_duration, max_size| unsafe {
        XmfMp4_SplitFile(input.as_ptr(), dir.path(output).as_ptr(), max_duration, max_size)
    };
    assert_eq!(split("a.b.mp4", 4 * SECOND, 0), 3);
    let files = ["a.b-1.mp4", "a.b-2.mp4", "a.b-3.mp4"].map(|name| dir.read(name));
    assert_eq!(files, [(4_000, vec![40]), (4_000, vec![40]), (2_000, vec![20])]);
    assert!(!dir.0.join("a.b-4.mp4").exists());

    let count = split("size", 0, 1_500);
    assert!(count > 1);
    for number in 1..=count {
        assert!(fs::metadata(dir.0.join(format!("size-{number}"))).unwrap().len() <= 1_500);
    }

    assert_eq!(split("c.mp4", 0, 0), ERROR_ARGUMENT);
    let split = |input: *const c_char, output: *const c_char| unsafe { XmfMp4_SplitFile(input, output, 1, 0) };
    assert_eq!(split(ptr::null(), input.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(split(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
}

#[test]
fn files_change_container() {
    const WEBM: u32 = 1;
    const MATROSKA: u32 = 2;
    const MP4: u32 = 3;
    let dir = TempDir::new("container");
    let input = dir.write("é.mp4", Some(OPUS));
    let convert = |input: &CString, output: &str, container, flags| {
        let mut left_out = u32::MAX;
        let output = dir.path(output);
        let result =
            unsafe { XmfMp4_ConvertContainer(input.as_ptr(), output.as_ptr(), container, flags, &mut left_out) };
        (result, left_out)
    };
    assert_eq!(convert(&input, "a.webm", WEBM, 0), (0, 0));
    assert_eq!(convert(&dir.path("a.webm"), "b.mp4", MP4, 0), (0, 0));
    assert_eq!(dir.read("b.mp4"), (10_000, vec![100, 100]));
    assert_eq!(convert(&input, "c.mkv", MATROSKA, 1), (0, 0));
    assert_eq!(convert(&dir.path("c.mkv"), "b.mp4", MP4, 1), (0, 0));
    assert_eq!(dir.read("b.mp4"), (10_000, vec![100, 100]));

    // H.264 cannot be in a WebM file.
    let mut header = MovieHeader::new(VideoTrack::new(Codec::H264));
    header.audio = Some(AudioTrack::opus(OPUS));
    let mut muxer = Muxer::new_seekable(File::create(dir.0.join("h264.mp4")).unwrap(), header).unwrap();
    muxer.write_frame(Frame::video(0, true, H264)).unwrap();
    muxer.write_frame(Frame::audio(0, &[0xFC, 1, 2])).unwrap();
    muxer.finalize_at(SECOND).unwrap();
    let h264 = dir.path("h264.mp4");
    assert_eq!(convert(&h264, "d.webm", WEBM, 0), (ERROR_TRACK, 1));
    assert!(!dir.0.join("d.webm").exists());
    assert_eq!(convert(&h264, "d.webm", WEBM, 1), (0, 1));
    assert_eq!(convert(&h264, "d.mkv", MATROSKA, 0), (0, 0));

    assert_eq!(convert(&input, "a.mp4", MP4, 0), (ERROR_ARGUMENT, 0));
    assert_eq!(convert(&input, "a.webm", 0, 0), (ERROR_ARGUMENT, 0));
    assert_eq!(convert(&input, "a.webm", 4, 0), (ERROR_ARGUMENT, 0));
    assert_eq!(convert(&input, "a.webm", WEBM, 2), (ERROR_ARGUMENT, 0));
    assert_eq!(convert(&dir.path("missing.mp4"), "a.webm", WEBM, 0), (ERROR_OPEN, 0));
    assert_eq!(convert(&input, "é.mp4", WEBM, 0), (ERROR_OPEN, 0));
    let convert = |input: *const c_char, output: *const c_char| unsafe {
        XmfMp4_ConvertContainer(input, output, WEBM, 0, ptr::null_mut())
    };
    assert_eq!(convert(input.as_ptr(), dir.path("a.webm").as_ptr()), 0);
    assert_eq!(convert(ptr::null(), input.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(convert(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
}

#[test]
fn segments_are_written_in_a_folder() {
    let dir = TempDir::new("segments");
    let input = dir.write("é.mp4", Some(OPUS));
    let write = |input: &CString, folder: &str, flags| {
        let mut left_out = u32::MAX;
        let folder = dir.path(folder);
        let result = unsafe { XmfMp4_WriteSegments(input.as_ptr(), folder.as_ptr(), SECOND, flags, &mut left_out) };
        (result, left_out)
    };
    assert_eq!(write(&input, "é", 0), (0, 0));
    for name in [
        "main.m3u8",
        "manifest.mpd",
        "video-init.mp4",
        "video-1.m4s",
        "audio-1.m4s",
    ] {
        assert!(dir.0.join("é").join(name).exists(), "{name}");
    }
    assert_eq!(write(&input, "a", 2), (ERROR_ARGUMENT, 0));
    assert_eq!(write(&dir.path("missing.mp4"), "a", 0), (ERROR_OPEN, 0));
    // A file is there.
    assert_eq!(write(&input, "é.mp4", 0), (ERROR_OPEN, 0));
    let write = |input, folder| unsafe { XmfMp4_WriteSegments(input, folder, 0, 1, ptr::null_mut()) };
    assert_eq!(write(input.as_ptr(), dir.path("é").as_ptr()), 0);
    assert_eq!(write(ptr::null(), input.as_ptr()), ERROR_ARGUMENT);
    assert_eq!(write(input.as_ptr(), ptr::null()), ERROR_ARGUMENT);
}

#[test]
fn tags_chapters_and_covers_are_changed() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1A\n rest of the picture";

    let text = |text: *const c_char| (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_str().unwrap());
    let dir = TempDir::new("metadata");
    let input = dir.write("é.mp4", Some(OPUS));
    let output = dir.path("a.mp4");
    let mut error = 1;
    let metadata = unsafe { XmfMp4Metadata_Read(input.as_ptr(), &mut error) };
    assert!(!metadata.is_null() && error == 0);
    unsafe { XmfMp4Metadata_RemoveTags(metadata, ptr::null()) };
    for (name, value) in [
        (c"TITLE", c"Un été"),
        (c"ARTIST", c"A"),
        (c"artist", c"B"),
        (c"x.y", c"z"),
    ] {
        assert_eq!(
            unsafe { XmfMp4Metadata_SetTag(metadata, name.as_ptr(), value.as_ptr()) },
            0
        );
    }
    assert_eq!(unsafe { XmfMp4Metadata_GetTagCount(metadata) }, 3);
    assert_eq!(unsafe { XmfMp4Metadata_RemoveTags(metadata, c"Artist".as_ptr()) }, 1);
    for (start, title) in [(3, c"End"), (0, c"Début")] {
        assert_eq!(
            unsafe { XmfMp4Metadata_AddChapter(metadata, start * SECOND, title.as_ptr()) },
            0
        );
    }
    assert_eq!(unsafe { XmfMp4Metadata_AddCover(metadata, PNG.as_ptr(), PNG.len()) }, 0);
    let wrong = unsafe { XmfMp4Metadata_AddCover(metadata, PNG[1..].as_ptr(), PNG.len() - 1) };
    assert_eq!(wrong, ERROR_UNSUPPORTED);
    for (name, value) in [
        (c"".as_ptr(), c"a".as_ptr()),
        (c"a".as_ptr(), c"".as_ptr()),
        (c"a".as_ptr(), ptr::null()),
    ] {
        assert_eq!(unsafe { XmfMp4Metadata_SetTag(metadata, name, value) }, ERROR_ARGUMENT);
    }
    assert_eq!(
        unsafe { XmfMp4Metadata_Write(metadata, input.as_ptr(), output.as_ptr()) },
        0
    );
    unsafe { XmfMp4Metadata_Free(metadata) };

    let metadata = unsafe { XmfMp4Metadata_Read(output.as_ptr(), ptr::null_mut()) };
    assert_eq!(unsafe { XmfMp4Metadata_GetTagCount(metadata) }, 2);
    let tag = |index| {
        let name = unsafe { XmfMp4Metadata_GetTagName(metadata, index) };
        let value = unsafe { XmfMp4Metadata_GetTagValue(metadata, index) };
        text(name).zip(text(value))
    };
    assert_eq!(
        [tag(0), tag(1), tag(2)],
        [Some(("TITLE", "Un été")), Some(("x.y", "z")), None]
    );
    assert_eq!(unsafe { XmfMp4Metadata_GetChapterCount(metadata) }, 2);
    let chapter = |index| {
        let mut start = 7;
        let title = text(unsafe { XmfMp4Metadata_GetChapter(metadata, index, &mut start) });
        (title, start)
    };
    assert_eq!(
        [chapter(0), chapter(1), chapter(2)],
        [(Some("Début"), 0), (Some("End"), 3 * SECOND), (None, 7)]
    );
    assert_eq!(unsafe { XmfMp4Metadata_GetCoverCount(metadata) }, 1);
    let mut size = 0;
    let cover = unsafe { XmfMp4Metadata_GetCover(metadata, 0, &mut size) };
    assert_eq!(unsafe { std::slice::from_raw_parts(cover, size) }, PNG);
    assert!(unsafe { XmfMp4Metadata_GetCover(metadata, 1, &mut size) }.is_null() && size == 0);
    // The movie is the same.
    let (mut with_chapters, without) = (dir.read("a.mp4"), dir.read("é.mp4"));
    assert_eq!(with_chapters.1.pop(), Some(2));
    assert_eq!(with_chapters, without);

    unsafe { XmfMp4Metadata_RemoveChapters(metadata) };
    unsafe { XmfMp4Metadata_RemoveCovers(metadata) };
    assert_eq!(
        unsafe { XmfMp4Metadata_Write(metadata, output.as_ptr(), dir.path("b.mp4").as_ptr()) },
        0
    );
    // A file cannot be copied to itself.
    let result = unsafe { XmfMp4Metadata_Write(metadata, output.as_ptr(), output.as_ptr()) };
    assert_eq!(result, ERROR_OPEN);
    unsafe { XmfMp4Metadata_Free(metadata) };
    let metadata = unsafe { XmfMp4Metadata_Read(dir.path("b.mp4").as_ptr(), ptr::null_mut()) };
    assert_eq!(unsafe { XmfMp4Metadata_GetTagCount(metadata) }, 2);
    assert_eq!(unsafe { XmfMp4Metadata_GetChapterCount(metadata) }, 0);
    assert_eq!(unsafe { XmfMp4Metadata_GetCoverCount(metadata) }, 0);
    unsafe { XmfMp4Metadata_Free(metadata) };

    let missing = unsafe { XmfMp4Metadata_Read(dir.path("missing.mp4").as_ptr(), &mut error) };
    assert!(missing.is_null() && error == ERROR_OPEN);
    unsafe { XmfMp4Metadata_Free(ptr::null_mut()) };
    assert_eq!(unsafe { XmfMp4Metadata_GetTagCount(ptr::null()) }, 0);
}

#[cfg(feature = "encryption")]
mod encryption {
    use core::ptr;
    use std::fs::{self, File};

    use xmf_ffi::*;
    use xmf_mp4::file::Reader;

    use super::{TempDir, ERROR_ARGUMENT, ERROR_OPEN, OPUS};

    const ERROR_ENCODED: i32 = -1011;
    const ERROR_WRONG_KEY: i32 = -1016;

    const CENC: u32 = 1;
    const CBCS: u32 = 2;

    /// This is `XmfMp4Key`.
    #[repr(C)]
    struct Key([u8; 16], [u8; 16]);

    const FIRST: Key = Key([1; 16], *b"the first secret");
    const SECOND: Key = Key([2; 16], *b"the other secret");

    /// Track, time, whether it is encrypted, and data.
    type Packet = (usize, i64, bool, Vec<u8>);

    fn packets(dir: &TempDir, name: &str) -> Vec<Packet> {
        let mut reader = Reader::new(File::open(dir.0.join(name)).unwrap()).unwrap();
        let mut packets = Vec::new();
        while let Some(packet) = reader.next_packet().unwrap() {
            let time = packet.presentation_ns;
            packets.push((packet.track, time, packet.is_encrypted, packet.data.to_vec()));
        }
        packets
    }

    fn change_key(dir: &TempDir, [input, output]: [&str; 2], old: &[Key], new: Option<&Key>, scheme: u32) -> i32 {
        let [input, output] = [input, output].map(|name| dir.path(name));
        let old_keys = if old.is_empty() {
            ptr::null()
        } else {
            old.as_ptr().cast()
        };
        let new_key = new.map_or(ptr::null(), |key| ptr::from_ref(key).cast());
        let count = old.len().try_into().unwrap();
        unsafe { XmfMp4_ChangeKey(input.as_ptr(), output.as_ptr(), old_keys, count, new_key, scheme) }
    }

    fn key_ids(dir: &TempDir, name: &str, capacity: u32) -> (i32, [[u8; 16]; 2]) {
        let mut ids = [[0; 16]; 2];
        let count = unsafe { XmfMp4_GetKeyIds(dir.path(name).as_ptr(), ids.as_mut_ptr().cast(), capacity) };
        (count, ids)
    }

    #[test]
    fn files_are_encrypted_and_decrypted() {
        let dir = TempDir::new("encrypt");
        dir.write("é.mp4", Some(OPUS));
        let clear = packets(&dir, "é.mp4");
        for scheme in [CENC, CBCS] {
            assert_eq!(change_key(&dir, ["é.mp4", "a.mp4"], &[], Some(&FIRST), scheme), 0);
            assert_eq!(key_ids(&dir, "a.mp4", 2), (1, [FIRST.0, [0; 16]]));
            let encrypted = packets(&dir, "a.mp4");
            assert!(encrypted.iter().all(|packet| packet.2));
            // The pictures are so small that they only have headers, which stay readable.
            let sound = |packets: &[Packet]| packets.iter().find(|packet| packet.0 == 1).unwrap().3.clone();
            assert_ne!(sound(&encrypted), sound(&clear));
            let file = fs::read(dir.0.join("a.mp4")).unwrap();
            assert!(!file.windows(16).any(|part| part == FIRST.1));

            // With another key, and a key that is not needed.
            let keys = [SECOND, FIRST];
            assert_eq!(
                change_key(&dir, ["a.mp4", "b.mp4"], &keys, Some(&SECOND), 3 - scheme),
                0
            );
            assert_eq!(key_ids(&dir, "b.mp4", 2), (1, [SECOND.0, [0; 16]]));
            assert_eq!(change_key(&dir, ["b.mp4", "c.mp4"], &keys, None, 0), 0);
            assert_eq!(key_ids(&dir, "c.mp4", 2), (0, [[0; 16]; 2]));
            assert_eq!(packets(&dir, "c.mp4"), clear);
        }
        // Two copies never have the same numbers.
        assert_eq!(change_key(&dir, ["é.mp4", "a.mp4"], &[], Some(&FIRST), CENC), 0);
        assert_eq!(change_key(&dir, ["é.mp4", "b.mp4"], &[], Some(&FIRST), CENC), 0);
        assert_ne!(packets(&dir, "a.mp4"), packets(&dir, "b.mp4"));
    }

    #[test]
    fn wrong_keys_are_errors() {
        let dir = TempDir::new("keys");
        dir.write("a.mp4", None);
        assert_eq!(change_key(&dir, ["a.mp4", "b.mp4"], &[], Some(&FIRST), CENC), 0);
        let change = |input, old: &[Key], new, scheme| {
            let result = change_key(&dir, [input, "c.mp4"], old, new, scheme);
            assert!(!dir.0.join("c.mp4").exists());
            result
        };
        assert_eq!(change("a.mp4", &[], None, CENC), ERROR_ARGUMENT);
        assert_eq!(change("a.mp4", &[], Some(&FIRST), 0), ERROR_ARGUMENT);
        assert_eq!(change("a.mp4", &[], Some(&FIRST), 3), ERROR_ARGUMENT);
        assert_eq!(change("a.mp4", &[FIRST], None, 0), ERROR_WRONG_KEY);
        assert_eq!(change("a.mp4", &[FIRST], Some(&SECOND), CENC), ERROR_WRONG_KEY);
        assert_eq!(change("b.mp4", &[SECOND], None, 0), ERROR_ENCODED);
        assert_eq!(change("b.mp4", &[], Some(&SECOND), CENC), ERROR_ENCODED);
        assert_eq!(change("absent.mp4", &[], Some(&FIRST), CENC), ERROR_OPEN);

        // Without room for the IDs.
        assert_eq!(key_ids(&dir, "b.mp4", 0), (1, [[0; 16]; 2]));
        let path = dir.path("b.mp4");
        assert_eq!(unsafe { XmfMp4_GetKeyIds(path.as_ptr(), ptr::null_mut(), 9) }, 1);
        assert_eq!(
            unsafe { XmfMp4_GetKeyIds(ptr::null(), ptr::null_mut(), 0) },
            ERROR_ARGUMENT
        );
        assert_eq!(key_ids(&dir, "absent.mp4", 1).0, ERROR_OPEN);
    }
}

#[cfg(not(feature = "encryption"))]
#[test]
fn encryption_can_be_left_out() {
    let dir = TempDir::new("no-encryption");
    let input = dir.write("a.mp4", None);
    let output = dir.path("b.mp4");
    let key = [0u8; 32];
    let result = unsafe { XmfMp4_ChangeKey(input.as_ptr(), output.as_ptr(), ptr::null(), 0, key.as_ptr().cast(), 1) };
    assert_eq!(result, -1018);
    assert!(!dir.0.join("b.mp4").exists());
}
