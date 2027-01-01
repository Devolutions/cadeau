//! Small files for HLS and DASH.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Cursor, Write};
use std::rc::Rc;

use xmf_mp4::file::{Encryption, Layout, MediaKind, Reader, SegmentOptions, WriteError};

use crate::protection::{movie, FIRST};

type Files = Rc<RefCell<BTreeMap<String, Vec<u8>>>>;

/// A file that stays in memory.
struct File(Files, String);

impl Write for File {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut files = self.0.borrow_mut();
        files.entry(self.1.clone()).or_default().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn options(min_duration_ns: u64) -> SegmentOptions {
    let mut options = SegmentOptions::default();
    options.min_duration_ns = min_duration_ns;
    options
}

/// Makes the files. Returns them with the number of tracks that are left out.
fn segments(encryption: Option<Encryption>) -> (BTreeMap<String, Vec<u8>>, usize) {
    let files = Files::default();
    let mut movie = movie();
    if let Some(encryption) = encryption {
        movie.encrypt(encryption, FIRST);
    }
    let create = |name: &str| Ok(File(Rc::clone(&files), name.to_owned()));
    let left_out = movie.write_segments(&options(2_000_000_000), create).expect("valid");
    let files = files.take();
    (files, left_out.len())
}

/// Returns the time, the size and whether it is a key frame for the packets of a kind.
fn packets(file: Vec<u8>, kind: MediaKind) -> Vec<(i64, Vec<u8>, bool)> {
    let mut reader = Reader::new(Cursor::new(file)).expect("valid");
    let track = reader
        .tracks()
        .iter()
        .position(|track| track.kind == kind)
        .expect("it is there");
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_packet().expect("valid") {
        if packet.track == track {
            packets.push((packet.presentation_time, packet.data.to_vec(), packet.is_keyframe));
        }
    }
    packets
}

fn text<'a>(files: &'a BTreeMap<String, Vec<u8>>, name: &str) -> &'a str {
    std::str::from_utf8(&files[name]).expect("it is a text")
}

#[test]
fn each_track_has_its_own_files() {
    let (files, left_out) = segments(None);
    assert_eq!(left_out, 1, "the chapters are not subtitles");
    let names: Vec<_> = files.keys().filter(|name| name.starts_with("video")).collect();
    assert_eq!(names, ["video-1.m4s", "video-2.m4s", "video-init.mp4", "video.m3u8"]);
    assert!(files.contains_key("audio2-init.mp4"));

    let whole = movie().write(Vec::new(), Layout::IndexFirst).expect("valid");
    for (kind, name) in [(MediaKind::Video, "video"), (MediaKind::Audio, "audio")] {
        let mut joined = files[&format!("{name}-init.mp4")].clone();
        for number in 1..=2 {
            let segment = &files[&format!("{name}-{number}.m4s")];
            assert_eq!(&segment[4..12], b"stypmsdh");
            joined.extend_from_slice(segment);
        }
        assert_eq!(packets(joined, kind), packets(whole.clone(), kind));
    }
}

#[test]
fn the_lists_have_all_the_files() {
    let (files, _) = segments(None);
    let main = text(&files, "main.m3u8");
    assert!(main.contains("CODECS=\"avc1."), "{main}");
    assert!(main.contains(",mp4a.40.2,"), "{main}");
    assert!(
        main.contains("RESOLUTION=320x240,AUDIO=\"audio\",SUBTITLES=\"text\"\nvideo.m3u8\n"),
        "{main}"
    );
    let video = text(&files, "video.m3u8");
    assert!(video.contains("#EXT-X-TARGETDURATION:2\n"), "{video}");
    assert!(
        video.contains("#EXT-X-MAP:URI=\"video-init.mp4\"\n#EXTINF:2.000000,\nvideo-1.m4s\n"),
        "{video}"
    );
    assert!(video.ends_with("video-2.m4s\n#EXT-X-ENDLIST\n"), "{video}");
    let manifest = text(&files, "manifest.mpd");
    assert!(manifest.contains("<S t=\"0\" d=\"2000\" r=\"1\"/>"), "{manifest}");
    for name in files.keys().filter(|name| name.ends_with("-init.mp4")) {
        assert!(manifest.contains(&format!("initialization=\"{name}\"")), "{name}");
    }
    let texts = text(&files, "text.vtt");
    assert!(
        texts.starts_with("WEBVTT\n\n00:00:00.500 --> 00:00:01.300\nA secret text that"),
        "{texts}"
    );
}

#[test]
fn an_encrypted_movie_stays_so() {
    let id = [0xAB; 16];
    let (files, left_out) = segments(Some(Encryption::cbcs(id, [9; 16])));
    assert_eq!(left_out, 3, "its texts would be readable");
    assert!(!files
        .keys()
        .any(|name| name.ends_with(".m3u8") || name.ends_with(".vtt")));
    let manifest = text(&files, "manifest.mpd");
    assert!(manifest.contains("value=\"cbcs\""), "{manifest}");
    assert!(
        manifest.contains("default_KID=\"abababab-abab-abab-abab-abababababab\""),
        "{manifest}"
    );

    let joined = ["video-init.mp4", "video-1.m4s", "video-2.m4s"]
        .map(|name| files[name].clone())
        .concat();
    let mut reader = Reader::new(Cursor::new(joined)).expect("valid");
    assert_eq!(reader.key_ids(), [id]);
    reader.add_key(id, FIRST);
    let clear = packets(
        movie().write(Vec::new(), Layout::IndexFirst).expect("valid"),
        MediaKind::Video,
    );
    for (_, data, _) in clear {
        assert_eq!(reader.next_packet().expect("valid").expect("it is there").data, data);
    }
}

#[test]
fn errors_of_the_output_are_told() {
    let mut count = 0;
    let create = |_: &str| {
        count += 1;
        match count {
            4 => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            _ => Ok(io::sink()),
        }
    };
    let result = movie().write_segments(&SegmentOptions::default(), create);
    assert!(matches!(result, Err(WriteError::Write(error)) if error.kind() == io::ErrorKind::PermissionDenied));
}
