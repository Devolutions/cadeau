//! Saves the tracks of a Matroska file as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::ffi::CStr;
use core::ptr;
use std::ffi::CString;
use std::fs::{self, File};
use std::path::PathBuf;
use std::{env, process};

use xmf_ffi::*;
use xmf_webm::{CodecId, Dimensions, Frame, Muxer, Packet, SegmentHeader, Track};

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;
const ERROR_NOTHING: i32 = -1012;
const ERROR_TRACK: i32 = -1019;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-extract-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Writes a file with pictures (PGS), MP3, VP8 and SRT.
fn write_film(dir: &TempDir) -> CString {
    let other = |id: &[u8]| CodecId::Other(id.to_vec());
    let mut header = SegmentHeader::new("tests");
    header.is_matroska = true;
    let tracks = [
        (Track::subtitles("S_HDMV/PGS"), &b"pgs"[..]),
        (Track::audio(other(b"A_MPEG/L3"), 48_000.0, 2), b"mp3"),
        (Track::video(CodecId::Vp8, Dimensions::new(64, 48)), b"vp8"),
        (Track::subtitles("S_TEXT/UTF8"), b"text"),
    ];
    let tracks = tracks.map(|(track, data)| (header.add_track(track).unwrap(), data));
    let mut muxer = Muxer::new_seekable(File::create(dir.0.join("film.mkv")).unwrap(), header).unwrap();
    for index in 0..2 {
        for (track, data) in tracks {
            let mut packet = Packet::new(Frame {
                track,
                timestamp_ns: index * 1_000_000_000,
                is_keyframe: true,
                discard_padding_ns: None,
                data,
            });
            packet.duration_ns = Some(500_000_000);
            muxer.write_packet(packet).unwrap();
        }
    }
    muxer.finalize().unwrap();
    dir.path("film.mkv")
}

#[test]
fn tracks_are_saved_alone() {
    let dir = TempDir::new();
    let film = write_film(&dir);
    let extension = |path: &CStr, track, capacity: u32| {
        let mut text = [b'x'; 16];
        let result = unsafe { XmfWebM_GetTrackExtension(path.as_ptr(), track, text.as_mut_ptr().cast(), capacity) };
        let end = text.iter().position(|byte| *byte == 0).unwrap_or(0);
        (result, String::from_utf8(text[..end].to_vec()).unwrap())
    };
    let extract = |path: &CStr, track, name: &str| {
        let output = dir.path(name);
        let result = unsafe { XmfWebM_ExtractTrack(path.as_ptr(), track, output.as_ptr()) };
        (result, fs::read(dir.0.join(name)).ok())
    };
    for (track, expected) in [(1, ""), (2, "mp3"), (3, "ivf"), (4, "srt")] {
        assert_eq!(extension(&film, track, 8), (0, expected.to_owned()));
    }
    let none = String::new();
    assert_eq!(extension(&film, 5, 8), (ERROR_NOTHING, none.clone()));
    assert_eq!(extension(&film, 0, 8), (ERROR_ARGUMENT, none.clone()));
    assert_eq!(extension(&film, 2, 4), (0, "mp3".to_owned()));
    // There is no room for the null character.
    assert_eq!(extension(&film, 2, 3), (ERROR_ARGUMENT, none.clone()));
    assert_eq!(extension(&dir.path("absent"), 1, 8), (ERROR_OPEN, none));
    let result = unsafe { XmfWebM_GetTrackExtension(film.as_ptr(), 1, ptr::null_mut(), 8) };
    assert_eq!(result, ERROR_ARGUMENT);

    assert_eq!(extract(&film, 2, "a.mp3"), (0, Some(b"mp3mp3".to_vec())));
    let (result, text) = extract(&film, 4, "a.srt");
    let text = String::from_utf8(text.unwrap()).unwrap();
    assert_eq!(result, 0);
    assert!(text.contains("00:00:01,000 --> 00:00:01,500"), "{text}");
    let (result, video) = extract(&film, 3, "a.ivf");
    assert_eq!((result, &video.unwrap()[..4]), (0, &b"DKIF"[..]));

    for (track, expected) in [(1, ERROR_TRACK), (5, ERROR_TRACK), (0, ERROR_ARGUMENT)] {
        assert_eq!(extract(&film, track, "none"), (expected, None), "{track}");
    }
    assert_eq!(extract(&dir.path("absent"), 1, "none"), (ERROR_OPEN, None));
    let content = fs::read(dir.0.join("film.mkv")).unwrap();
    assert_eq!(extract(&film, 2, "film.mkv"), (ERROR_OPEN, Some(content)));
    assert_eq!(extract(&dir.path("a.mp3"), 1, "none"), (ERROR_INVALID_FILE, None));
    assert_eq!(
        unsafe { XmfWebM_ExtractTrack(film.as_ptr(), 1, ptr::null()) },
        ERROR_ARGUMENT
    );
}
