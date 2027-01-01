//! Runs the program on recordings, as users do.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::slice;

use miniz_oxide::deflate::compress_to_vec_zlib;
use xmf_aes::Aes128;
use xmf_image::{Image, ImageFormat};
use xmf_media::VideoCodec;
use xmf_mp4::file::Description;
use xmf_sign::SigningKey;
use xmf_webm::{
    check_event_list, BlockAddition, Chapter, CodecId, Dimensions, Encryption, EventListCheck, Frame, FrameCipher,
    Muxer, Packet, Reader, SegmentHeader, Tag, TagTarget, TextCue, TextKind, Track,
};

#[allow(dead_code)] // Each program that uses it needs a part of it.
#[path = "../../xmf-media/tests/recordings/mod.rs"]
mod recordings;

#[path = "../../xmf-media/tests/event_lists/mod.rs"]
mod event_lists;

const MS: u64 = 1_000_000;

/// Folder that is removed at the end of a test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cadeau-cli-{}-{name}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }

    fn file(&self, name: impl AsRef<Path>, data: &[u8]) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, data).unwrap();
        path
    }

    fn names(&self) -> Vec<String> {
        let entries = fs::read_dir(&self.0).unwrap();
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Result {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Result {
    /// Checks a failure, whose message has one line.
    #[track_caller]
    fn check_failure(&self, code: i32, message: &str) {
        assert_eq!(self.code, code, "{self:?}");
        assert_eq!(self.stdout, "");
        assert!(
            self.stderr.starts_with("cadeau: ") && self.stderr.contains(message),
            "{self:?}"
        );
        assert_eq!(self.stderr.lines().count(), 1, "{self:?}");
    }

    #[track_caller]
    fn check_success(&self) {
        assert_eq!((self.code, self.stderr.as_str()), (0, ""), "{self:?}");
    }
}

fn cadeau() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cadeau"))
}

fn run<S: AsRef<OsStr>>(args: impl IntoIterator<Item = S>) -> Result {
    let output = cadeau().args(args).output().unwrap();
    Result {
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Runs a command with a file.
fn with_file(command: &str, path: &Path, others: &[&str]) -> Result {
    let args = [OsStr::new(command), path.as_ref()].into_iter();
    run(args.chain(others.iter().map(OsStr::new)))
}

/// Runs a command that makes a file.
fn to_file(command: &str, path: &Path, output: &Path, others: &[&str]) -> Result {
    let args = [OsStr::new(command), path.as_ref(), "-o".as_ref(), output.as_ref()].into_iter();
    run(args.chain(others.iter().map(OsStr::new)))
}

struct TestCipher;

impl FrameCipher for TestCipher {
    fn apply(&mut self, _: [u8; 8], data: &mut [u8]) {
        data.iter_mut().for_each(|byte| *byte ^= 0x5A);
    }
}

/// Video, sound and events, with texts that nobody should print as they are. The frames cannot be decoded.
fn rich(encryption: Option<Encryption>) -> Vec<u8> {
    let mut header = SegmentHeader::new("test");
    header.title = Some("Été\u{202E}".into());
    let mut video = Track::video(CodecId::Vp8, Dimensions::new(640, 480));
    video.encryption = encryption;
    let video = header.add_track(video).unwrap();
    let sound = header.add_track(Track::audio(CodecId::Opus, 48_000.0, 2)).unwrap();
    let mut events = Track::text(TextKind::Metadata);
    events.name = Some(b"Events".to_vec());
    let events = header.add_track(events).unwrap();
    header.tags = vec![Tag::new("USER", "alice"), Tag::new("SESSION", "42\u{1B}[31m red")];
    let mut about_sound = Tag::new("SOURCE", "microphone");
    about_sound.targets = vec![TagTarget::Track(sound)];
    header.tags.push(about_sound);
    header.chapters = vec![Chapter::new(0, "Start"), Chapter::new(1500 * MS, "Café\n")];

    let has_cipher = header.tracks[0].encryption.is_some();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    if has_cipher {
        muxer.set_cipher(TestCipher, 1).unwrap();
    }
    let texts = [
        (500, "window", "Notepad"),
        (1500, "command", "dir\nexit"),
        (2500, "window", "\u{1B}]0;owned\u{7}, \"é\""),
        (2600, "", "=1+1"),
    ];
    let mut texts = texts.iter().peekable();
    for index in 0..30u64 {
        let time_ns = index * 100 * MS;
        let is_keyframe = matches!(index, 0 | 8 | 20);
        let start: &[u8] = if is_keyframe {
            b"\x10\0\0\x9D\x01\x2A\x80\x02\xE0\x01"
        } else {
            b"\x11\0\0"
        };
        for (track, is_keyframe, data) in [(video, is_keyframe, start), (sound, true, b"\xFC\xFF\xFE")] {
            let frame = Frame {
                track,
                timestamp_ns: time_ns,
                is_keyframe,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).unwrap();
        }
        while let Some((time_ms, kind, text)) = texts.next_if(|(time_ms, _, _)| time_ms * MS <= time_ns) {
            let mut cue = TextCue::new(text);
            cue.identifier = kind;
            muxer.write_text(events, time_ms * MS, None, &cue).unwrap();
        }
    }
    muxer.finalize().unwrap().into_inner()
}

/// Compares with a file of the repository, or writes it if `CADEAU_UPDATE_EXPECTED` is set.
///
/// Programs rely on the JSON: only new fields can be added.
#[track_caller]
fn check_expected(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/expected").join(name);
    if std::env::var_os("CADEAU_UPDATE_EXPECTED").is_some() {
        fs::write(&path, actual).unwrap();
    }
    let expected = fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
    assert!(expected == actual.replace("\r\n", "\n"), "{name}:\n{actual}");
}

#[test]
fn info_tells_what_a_recording_has() {
    let folder = Folder::new("info");
    let data = rich(None);
    let path = folder.file("rich.webm", &data);
    let text = with_file("info", &path, &[]);
    text.check_success();
    let size = data.len().to_string();
    let size_text = format!("{},{} bytes", &size[..size.len() - 3], &size[size.len() - 3..]);
    check_expected("info.txt", &text.stdout.replace(&size_text, "SIZE bytes"));
    let json = with_file("info", &path, &["--json"]);
    json.check_success();
    assert!(json.stdout.is_ascii());
    check_expected(
        "info.json",
        &json.stdout.replace(&format!("\"size\": {size}"), "\"size\": 0"),
    );
}

#[test]
fn info_reads_all_codecs() {
    let folder = Folder::new("codecs");
    for (codec, name) in recordings::codecs().zip(["vp8", "vp9", "av1", "h264"]) {
        // The name does not tell the format.
        let path = folder.file(name, &recordings::recording(codec));
        let info = with_file("info", &path, &["--json"]);
        info.check_success();
        let container = if codec == VideoCodec::H264 { "mp4" } else { "webm" };
        for expected in [
            format!("\"container\": \"{container}\""),
            format!("\"codec\": \"{name}\", \"width\": 160, \"height\": 96, \"frames\": 20"),
            "\"keyFrames\": 4, \"maxKeyFrameGapNs\": 1000000000".to_owned(),
            "\"problems\": []".to_owned(),
        ] {
            assert!(info.stdout.contains(&expected), "{expected}: {}", info.stdout);
        }
        assert_eq!(info.stdout.contains("\"isFinished\": true"), container == "webm");
        assert_eq!(with_file("info", &path, &[]).code, 0);
    }
}

#[test]
fn info_shows_the_chapters_of_mp4_files() {
    use xmf_mp4::file::{
        AudioSettings, Chapter, CodecName, Layout, MovieBuilder, NewPacket, NewTrack, PcmFormat, TrackFormat,
    };

    let folder = Folder::new("mp4-chapters");
    let mut builder = MovieBuilder::new();
    let codec = CodecName::Pcm(PcmFormat::new_integer(16, false));
    let format = TrackFormat::audio(codec, None, AudioSettings::new(1, 48_000.0));
    let track = builder.add_track(NewTrack::new(format, 48_000)).unwrap();
    for time in (0..144_000).step_by(1000) {
        builder.push(track, &NewPacket::new(time, &[1; 2000])).unwrap();
    }
    let mut movie = builder.finish(Cursor::new(Vec::new())).unwrap();
    let chapters = [(0, "Start"), (1_500 * MS, "Café"), (2_500 * MS, "End")];
    movie.set_chapters(&chapters.map(|(start_ns, title)| Chapter {
        start_ns,
        title: title.to_owned(),
    }));
    let path = folder.file("sound.mp4", &movie.write(Vec::new(), Layout::IndexLast).unwrap());
    let info = with_file("info", &path, &[]);
    info.check_success();
    for expected in ["0:00:00.000  Start", "0:00:01.500  Café", "0:00:02.500  End"] {
        assert!(info.stdout.contains(expected), "{info:?}");
    }
}

#[test]
fn info_reads_mp4_files_of_other_programs() {
    let folder = Folder::new("other-mp4");
    let mut data = recordings::recording(VideoCodec::H264);
    // This file only has to look like another codec.
    for (old, new) in [(b"avc1", b"hvc1"), (b"avcC", b"hvcC")] {
        let mut position = 0;
        while let Some(found) = data[position..].windows(4).position(|bytes| bytes == old) {
            position += found;
            data[position..position + 4].copy_from_slice(new);
        }
    }
    let path = folder.file("other.mp4", &data);
    let info = with_file("info", &path, &["--json"]);
    info.check_success();
    for expected in [
        "\"codec\": \"hevc\", \"width\": 160, \"height\": 96, \"frames\": 20",
        "\"keyFrames\": 4, \"maxKeyFrameGapNs\": 1000000000",
    ] {
        assert!(info.stdout.contains(expected), "{expected}: {}", info.stdout);
    }
    let text = with_file("info", &path, &[]);
    text.check_success();
    assert!(text.stdout.contains("Video, HEVC, 160x96"), "{}", text.stdout);

    let output = folder.path("copy.mp4");
    to_file("remux", &path, &output, &[]).check_success();
    let copy = with_file("info", &output, &[]);
    let lines = |text: &str| text.lines().skip(2).map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(lines(&copy.stdout), lines(&text.stdout));
}

#[test]
fn info_finds_damage() {
    let folder = Folder::new("damage");
    let data = rich(None);
    let path = folder.file("cut.webm", &data[..data.len() / 2]);
    let text = with_file("info", &path, &[]);
    assert_eq!((text.code, text.stderr.as_str()), (3, ""), "{text:?}");
    assert!(
        text.stdout.contains("Problems     the end is missing, at 0:00:"),
        "{text:?}"
    );
    let json = with_file("info", &path, &["--json"]);
    assert_eq!(json.code, 3);
    assert!(
        json.stdout.contains("{\"kind\": \"truncated\", \"offset\": "),
        "{json:?}"
    );
    assert!(json.stdout.contains("\"isFinished\": true"));
}

#[test]
fn unfinished_recordings_are_not_damaged() {
    let folder = Folder::new("live");
    let packets = recordings::encode(VideoCodec::Vp8);
    let (header, track) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    let path = folder.path("live.webm");
    let mut muxer = Muxer::new_live(File::create(&path).unwrap(), header).unwrap();
    for packet in &packets {
        muxer.write_frame(recordings::frame(track, packet)).unwrap();
    }
    // Something still writes it.
    let text = with_file("info", &path, &[]);
    text.check_success();
    assert!(
        text.stdout.contains("Duration     0:00:03.") && text.stdout.contains(", not finished\n"),
        "{text:?}"
    );
    assert!(with_file("info", &path, &["--json"])
        .stdout
        .contains("\"isFinished\": false"));
    with_file("events", &path, &[]).check_success();
    drop(muxer);

    // The last frame is not complete.
    let data = fs::read(&path).unwrap();
    let text = with_file("info", &folder.file("cut.webm", &data[..data.len() - 5]), &[]);
    text.check_success();
    assert!(text.stdout.contains("Problems     the end is missing, at "), "{text:?}");

    let output = folder.path("copy.webm");
    to_file("remux", &path, &output, &[]).check_success();
    let json = with_file("info", &output, &["--json"]);
    json.check_success();
    assert!(
        json.stdout.contains("\"isFinished\": true") && json.stdout.contains("\"frames\": 20"),
        "{json:?}"
    );
}

#[test]
fn encrypted_recordings_have_no_frames() {
    let folder = Folder::new("encrypted");
    let path = folder.file("a.webm", &rich(Some(Encryption::new(b"key"))));
    let text = with_file("info", &path, &[]);
    text.check_success();
    let expected = "encrypted, key ID 6b6579\n             without the key, its frames cannot be read\n";
    assert!(text.stdout.contains(expected), "{text:?}");
    let json = with_file("info", &path, &["--json"]);
    assert!(
        json.stdout
            .contains("\"height\": 480, \"encoding\": \"encrypted\", \"keyId\": \"6b6579\"}"),
        "{json:?}"
    );
    // They are not encrypted.
    assert!(with_file("events", &path, &[]).stdout.contains("Notepad"));
}

#[test]
fn events_have_three_formats() {
    let folder = Folder::new("events");
    let path = folder.file("rich.webm", &rich(None));
    for (option, name) in [
        (None, "events.txt"),
        (Some("--json"), "events.json"),
        (Some("--csv"), "events.csv"),
    ] {
        let options = Vec::from_iter(option);
        let printed = with_file("events", &path, &options);
        printed.check_success();
        check_expected(name, &printed.stdout);

        let output = folder.path(name);
        let result = to_file("events", &path, &output, &options);
        result.check_success();
        assert_eq!(result.stdout, "");
        let mark = if name == "events.csv" { "\u{FEFF}" } else { "" };
        assert!(fs::read_to_string(&output).unwrap() == format!("{mark}{}", printed.stdout));
    }
    let names = folder.names();
    assert_eq!(names, ["events.csv", "events.json", "events.txt", "rich.webm"]);

    let path = folder.file("none.webm", &recordings::recording(VideoCodec::Vp8));
    assert_eq!(with_file("events", &path, &[]).stdout, "");
    assert_eq!(
        with_file("events", &path, &["--json"]).stdout,
        "{\"version\": 1, \"events\": []}\n"
    );
    let path = folder.file("a.mp4", &recordings::recording(VideoCodec::H264));
    assert_eq!(with_file("events", &path, &[]).stdout, "");
}

#[test]
fn mp4_files_have_sound_events_and_tags() {
    let packets = recordings::encode(VideoCodec::H264);
    let mut header = xmf_mp4::MovieHeader::new(xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264));
    header.audio = Some(xmf_mp4::AudioTrack::opus(
        *b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0",
    ));
    header.events = true;
    header.tags = vec![("USER".to_owned(), "somebody".to_owned())];
    let mut muxer = xmf_mp4::Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &packets {
        let frame = xmf_mp4::Frame::video(packet.time_ns, packet.is_key_frame, &packet.data);
        muxer.write_frame(frame).unwrap();
        let sound = xmf_mp4::Frame::audio(packet.time_ns, &[0xFC, 1, 2]);
        muxer.write_frame(sound).unwrap();
    }
    muxer.write_event(3_900_000_000, "window", "Notepad").unwrap();
    let folder = Folder::new("mp4-extras");
    let path = folder.file("a.mp4", &muxer.finalize_at(4_000_000_000).unwrap().into_inner());
    let copy = folder.path("copy.mp4");
    to_file("remux", &path, &copy, &[]).check_success();
    for path in [&path, &copy] {
        let info = with_file("info", path, &[]).stdout;
        assert!(info.contains("Track 1      Video, H.264, 160x96"), "{info}");
        assert!(
            info.contains("Track 2      Audio, Opus, 48000 Hz, 2 channels\n             20 frames, 60 bytes\n"),
            "{info}"
        );
        assert!(
            info.contains("Track 3      Text, 3GPP, \"Events\"\n             1 text,"),
            "{info}"
        );
        assert!(info.contains("Tags         USER = somebody\n"), "{info}");
        let events = with_file("events", path, &["--json"]).stdout;
        let event = "{\"timeNs\": 3900000000, \"track\": 3, \"kind\": \"window\", \"text\": \"Notepad\"}";
        assert!(events.contains(event), "{events}");
    }
}

#[test]
fn damaged_events_are_told() {
    let folder = Folder::new("damaged-events");
    let mut data = rich(None);
    let at = data.windows(7).position(|bytes| bytes == b"Notepad").unwrap();
    data[at] = 0xFF; // This is not UTF-8.
    let path = folder.file("a.webm", &data);
    let result = with_file("events", &path, &[]);
    assert_eq!((result.code, result.stdout.lines().count()), (3, 3), "{result:?}");
    assert!(
        result
            .stderr
            .contains("is damaged: the event at 0:00:00.500 is not a text"),
        "{result:?}"
    );
}

#[test]
fn remux_keeps_everything() {
    let folder = Folder::new("remux");
    let path = folder.file("rich.webm", &rich(None));
    let output = folder.path("copy.webm");
    let result = to_file("remux", &path, &output, &[]);
    result.check_success();
    assert_eq!(result.stdout, "");
    for (command, option) in [("info", "--json"), ("events", "--json")] {
        let lines = |path| {
            let result = with_file(command, path, &[option]);
            let lines = result.stdout.lines().filter(|line| !line.starts_with("  \"size\""));
            lines.map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(lines(&output), lines(&path));
    }
    // The index comes before the frames. The table at the start of the file has the same numbers, so it is skipped.
    let data = fs::read(&output).unwrap();
    let find = |id: &[u8]| data.windows(4).rposition(|bytes| bytes == id).unwrap();
    let tracks = find(b"\x16\x54\xAE\x6B");
    let find_after = |id: &[u8]| data[tracks..].windows(4).position(|bytes| bytes == id).unwrap();
    assert!(find_after(b"\x1C\x53\xBB\x6B") < find_after(b"\x1F\x43\xB6\x75"));

    let path = folder.file("a.mp4", &recordings::recording(VideoCodec::H264));
    let output = folder.path("copy.mp4");
    to_file("remux", &path, &output, &[]).check_success();
    assert!(with_file("info", &output, &[])
        .stdout
        .contains("20 frames, 4 key frames"));
}

#[test]
fn remux_changes_the_container() {
    let folder = Folder::new("remux-container");
    let path = folder.file("rich.webm", &rich(None));
    let [mp4, mkv, webm] = ["copy.mp4", "copy.mkv", "copy.webm"].map(|name| folder.path(name));
    to_file("remux", &path, &mp4, &[]).check_success();
    to_file("remux", &mp4, &mkv, &[]).check_success();
    to_file("remux", &mkv, &webm, &[]).check_success();
    let events = |path| with_file("events", path, &["--json"]).stdout;
    // MP4 files always have a kind.
    let expected = events(&path).replace(r#""kind": """#, r#""kind": "text""#);
    assert!(expected.contains("Notepad"));
    for copy in [&mp4, &mkv, &webm] {
        assert_eq!(events(copy), expected);
    }

    let path = folder.file("theora.mkv", &matroska(&["V_VP8", "V_THEORA", "S_TEXT/UTF8"]));
    let refused = to_file("remux", &path, &mp4, &["--force"]);
    assert!(refused.code != 0 && refused.stderr.contains("V_THEORA"), "{refused:?}");
    let result = to_file("remux", &path, &mp4, &["--leave-out-tracks", "--force"]);
    result.check_success();
    assert!(result.stdout.contains("V_THEORA"), "{result:?}");
    let result = to_file("remux", &path, &mp4, &["--force", "--leave-out-tracks", "--fragments"]);
    assert!(result.code != 0, "{result:?}");
}

#[test]
fn tag_changes_tags_chapters_and_covers() {
    let folder = Folder::new("tag");
    let webm = folder.file("rich.webm", &rich(None));
    let path = folder.path("a.mp4");
    to_file("remux", &webm, &path, &[]).check_success();
    let cover = folder.file("cover.png", b"\x89PNG\r\n\x1A\n rest");

    let output = folder.path("b.mp4");
    let cover = cover.to_str().unwrap();
    let options = [
        "--no-tags",
        "--set",
        "title=A=B",
        "--set=ARTIST=One",
        "--chapter",
        "0=Start",
        "--cover",
        cover,
    ];
    to_file("tag", &path, &output, &options).check_success();
    let description = Description::read_file(&output).unwrap();
    let tags: Vec<_> = description
        .tags
        .iter()
        .map(|(name, value)| (&name[..], &value[..]))
        .collect();
    assert_eq!(tags, [("TITLE", "A=B"), ("ARTIST", "One")]);
    assert_eq!(description.chapters.len(), 1);
    assert_eq!(description.chapters[0].title, "Start");
    assert_eq!(description.covers.len(), 1);

    let other = folder.path("c.mp4");
    let options = ["--remove", "artist", "--no-chapters", "--no-covers"];
    to_file("tag", &output, &other, &options).check_success();
    let description = Description::read_file(&other).unwrap();
    assert_eq!(description.tags, [("TITLE".to_owned(), "A=B".to_owned())]);
    assert!(description.chapters.is_empty() && description.covers.is_empty());

    let wrong = |path: &Path, options: &[&str], code, message| {
        to_file("tag", path, &folder.path("d.mp4"), options).check_failure(code, message);
    };
    wrong(&path, &[], 2, "nothing to change");
    wrong(&path, &["--set", "TITLE"], 2, "TITLE=Demo");
    wrong(&path, &["--set", "a=b", "--set", "A=c"], 2, "two values");
    wrong(&path, &["--chapter", "x=y"], 2, "1:30=Setup");
    wrong(
        &path,
        &["--cover", path.to_str().unwrap()],
        1,
        "is not a JPEG, PNG or BMP file",
    );
    wrong(&webm, &["--no-tags"], 1, "is not an MP4 file");
}

#[test]
fn segment_makes_small_files() {
    let folder = Folder::new("segment");
    let path = folder.file("rich.webm", &rich(None));
    let output = folder.path("site");
    to_file("segment", &path, &output, &["--min-time", "1"]).check_success();
    let list = fs::read_to_string(output.join("main.m3u8")).unwrap();
    assert!(
        list.starts_with("#EXTM3U\n") && list.ends_with("video.m3u8\n"),
        "{list}"
    );
    let list = fs::read_to_string(output.join("video.m3u8")).unwrap();
    for name in list.lines().filter(|line| !line.starts_with('#')) {
        assert!(output.join(name).is_file(), "{name}");
    }
    assert!(output.join("manifest.mpd").is_file());

    // The folder has files now.
    to_file("segment", &path, &output, &[]).check_failure(1, "--force");
    to_file("segment", &path, &output, &["--force"]).check_success();
}

/// Matroska file with these codecs, and an attached file. Tracks are compressed if `+zlib` follows the codec.
fn matroska(codecs: &[&str]) -> Vec<u8> {
    let other = |id: &str| CodecId::Other(id.into());
    let mut header = SegmentHeader::new("test");
    for (id, uid) in codecs.iter().zip(1..) {
        let codec = id.trim_end_matches("+zlib");
        let mut track = match codec {
            "V_VP8" => Track::video(CodecId::Vp8, Dimensions::new(640, 480)),
            "S_TEXT/UTF8" => Track::srt(),
            _ if id.starts_with('S') => Track::subtitles(codec),
            _ if id.starts_with('V') => Track::video(other(codec), Dimensions::new(640, 480)),
            _ => Track::audio(other(codec), 48_000.0, 2),
        };
        track.uid = Some(uid);
        track.name = Some(b"0123456789".to_vec()).filter(|_| codec != *id);
        header.add_track(track).unwrap();
    }
    let tracks: Vec<_> = (0..codecs.len())
        .map(|index| header.track_number(index).unwrap())
        .collect();
    let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
    for index in 0..5 {
        for (track, codec) in tracks.iter().zip(codecs) {
            let data: &[u8] = if codec.starts_with("V_VP8") {
                b"\x10\0\0\x9D\x01\x2A\x80\x02\xE0\x01"
            } else {
                b"<b>text</b>"
            };
            let is_compressed = codec.ends_with("+zlib");
            let compressed = compress_to_vec_zlib(data, 6);
            let mut packet = Packet::new(Frame {
                track: *track,
                timestamp_ns: index * 40 * MS,
                is_keyframe: true,
                discard_padding_ns: None,
                data: if is_compressed { &compressed } else { data },
            });
            packet.duration_ns = Some(30 * MS).filter(|_| codec.starts_with('S'));
            muxer.write_packet(packet).unwrap();
        }
    }
    let mut data = muxer.finalize().unwrap();
    // The names become elements of the same size, which tell that the frames are compressed.
    let name = b"\x53\x6E\x8A0123456789";
    while let Some(start) = data.windows(name.len()).position(|bytes| bytes == name) {
        data[start..start + name.len()].copy_from_slice(b"\x6D\x80\x8A\x62\x40\x87\x50\x34\x84\x42\x54\x81\0");
    }
    let element = |id: &[u8], content: &[u8]| {
        let size = 0x80 | u8::try_from(content.len()).unwrap();
        [id, &[size], content].concat()
    };
    let attached = [
        element(b"\x46\x6E", b"a\x1Bb.ttf"),
        element(b"\x46\x60", b"font/ttf"),
        element(b"\x46\xAE", b"\x01"),
        element(b"\x46\x5C", b"font"),
    ]
    .concat();
    let attached = element(b"\x19\x41\xA4\x69", &element(b"\x61\xA7", &attached));
    // The first thing in the segment, after its size of 8 bytes.
    let segment = data.windows(4).position(|bytes| bytes == b"\x18\x53\x80\x67").unwrap();
    data.splice(segment + 12..segment + 12, attached);
    data
}

#[test]
fn files_are_changed_in_place() {
    let folder = Folder::new("edit");
    let live = folder.file("live.mkv", &matroska(&["V_VP8", "S_TEXT/UTF8"]));
    with_file("edit", &live, &["--title", "a"]).check_failure(1, "make a copy with \"cadeau remux\" first");
    let path = folder.path("a.mkv");
    to_file("remux", &live, &path, &[]).check_success();
    let notes = folder.file("notes.txt", b"some text");
    let notes = notes.to_str().unwrap();
    let options = [
        "--title",
        "A title",
        "--tag",
        "ARTIST=A=B",
        "--chapter",
        "0=Start",
        "--chapter",
        "1.5=End",
    ];
    let result = with_file("edit", &path, &options);
    result.check_success();
    assert_eq!(result.stdout, "");
    with_file("edit", &path, &["--attach", notes, "--tag", "PLACE=Here"]).check_success();
    let info = with_file("info", &path, &[]).stdout;
    for expected in [
        "A title",
        "ARTIST",
        "A=B",
        "PLACE",
        "Start",
        "End",
        "notes.txt (text/plain, 9 bytes)",
        "b.ttf",
    ] {
        assert!(info.contains(expected), "{expected}: {info}");
    }
    with_file("check", &path, &[]).check_success();

    let options = [
        "--title=",
        "--remove-tag",
        "ARTIST",
        "--remove-chapters",
        "--detach",
        "notes.txt",
    ];
    with_file("edit", &path, &options).check_success();
    let info = with_file("info", &path, &[]).stdout;
    for removed in ["A title", "ARTIST", "Start", "notes.txt"] {
        assert!(!info.contains(removed), "{removed}: {info}");
    }
    assert!(info.contains("PLACE") && info.contains("b.ttf"), "{info}");
    with_file("check", &path, &[]).check_success();

    let before = fs::read(&path).unwrap();
    with_file("edit", &path, &["--detach", "notes.txt"]).check_failure(1, "has no attached file \"notes.txt\"");
    with_file("edit", &path, &[]).check_failure(2, "nothing tells what to change");
    with_file("edit", &path, &["--tag", "=a"]).check_failure(2, "is not a tag such as ARTIST=Someone");
    with_file("edit", &path, &["--tag", "A="]).check_failure(2, "a tag needs a text");
    with_file("edit", &path, &["--chapter", "a=b"]).check_failure(2, "is not a chapter such as 1:30=Title");
    assert!(fs::read(&path).unwrap() == before);

    let path = folder.file("a.mp4", &recordings::recording(VideoCodec::H264));
    with_file("edit", &path, &["--title", "a"]).check_failure(1, "it is not a WebM file");
}

#[test]
fn wrong_checksums_are_found() {
    let folder = Folder::new("checksums");
    let mut file = matroska(&["V_VP8"]);
    // Empty tags, with the checksum of no bytes, in a segment whose size becomes unknown.
    let tags = [0x12, 0x54, 0xC3, 0x67, 0x86, 0xBF, 0x84, 0, 0, 0, 0];
    let segment = file.windows(4).position(|id| id == [0x18, 0x53, 0x80, 0x67]).unwrap();
    file[segment + 4..segment + 12].copy_from_slice(&[1, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let offset = file.len();
    file.extend_from_slice(&tags);
    let path = folder.file("a.mkv", &file);
    let message = "a part does not have its checksum";
    assert!(!with_file("check", &path, &[]).stdout.contains(message));
    *file.last_mut().unwrap() = 1;
    let path = folder.file("b.mkv", &file);
    let result = with_file("check", &path, &[]);
    let expected = format!("{message} (offset {offset}, 11 bytes)");
    assert!(result.stdout.contains(&expected), "{}", result.stdout);
}

#[test]
fn tracks_and_attached_files_are_saved() {
    let folder = Folder::new("extract");
    let path = folder.file("a.mkv", &matroska(&["V_VP8", "S_TEXT/UTF8", "S_HDMV/PGS+zlib"]));
    let output = folder.path("a.ivf");
    to_file("extract", &path, &output, &["--track", "1"]).check_success();
    let ivf = fs::read(&output).unwrap();
    assert!(ivf.starts_with(b"DKIF") && ivf[24] == 5, "{:?}", &ivf[..32]);
    let output = folder.path("a.srt");
    to_file("extract", &path, &output, &["--track", "2"]).check_success();
    let text = fs::read_to_string(&output).unwrap();
    assert!(
        text.starts_with("1\n00:00:00,000 --> ") && text.contains("\n\n5\n"),
        "{text}"
    );

    let output = folder.path("b.ttf");
    let info = Reader::new_complete(File::open(&path).unwrap()).unwrap();
    let name = String::from_utf8(info.attachments()[0].name.clone()).unwrap();
    to_file("extract", &path, &output, &["--attached", &name]).check_success();
    assert_eq!(fs::read(&output).unwrap().len(), 4);

    let output = folder.path("c");
    for (options, code, message) in [
        (&["--track", "3"][..], 1, "no file format can have this track alone"),
        (&["--track", "4"], 1, "has no track 4"),
        (&["--track", "0"], 2, "is not the number of a track"),
        (&["--attached", "c"], 1, "has no attached file \"c\""),
        (&[], 2, "is needed"),
    ] {
        to_file("extract", &path, &output, options).check_failure(code, message);
        assert!(!output.exists());
    }
}

#[test]
fn matroska_files_become_webm() {
    const LINE: &str = "Attached     a\\u{1b}b.ttf (font/ttf, 4 bytes)\n";
    const LOST_FILE: &str = "Left out the attached file \"a\\u{1b}b.ttf\"\n";
    let folder = Folder::new("matroska");
    let doc_type = |path: &Path| {
        let data = fs::read(path).unwrap();
        let has = |name: &[u8]| data[..64].windows(name.len()).any(|bytes| bytes == name);
        (has(b"webm"), has(b"matroska"))
    };
    let path = folder.file("a.mkv", &matroska(&["V_VP8", "S_TEXT/UTF8"]));
    assert_eq!(doc_type(&path), (false, true));
    let output = folder.path("a.WebM");
    let result = to_file("remux", &path, &output, &[]);
    result.check_success();
    assert_eq!(result.stdout, LOST_FILE);
    assert_eq!(doc_type(&output), (true, false));
    let info = with_file("info", &output, &[]).stdout;
    assert!(
        info.contains("5 frames") && info.contains("WebVTT") && info.contains("5 texts"),
        "{info}"
    );
    with_file("check", &output, &[]).check_success();

    // Another name keeps the format, and all the tracks.
    let path = folder.file("b.mkv", &matroska(&["V_MPEG4/ISO/AVC", "V_VP8", "A_AAC"]));
    let output = folder.path("copy.mkv");
    let result = to_file("remux", &path, &output, &[]);
    result.check_success();
    assert_eq!(result.stdout, "");
    assert_eq!(doc_type(&output), (false, true));
    let reader = Reader::new(File::open(&output).unwrap()).unwrap();
    assert_eq!(reader.header().tracks.len(), 3);

    // Also the subtitles that WebM does not have, by all the commands that copy.
    let all = folder.file("d.mkv", &matroska(&["V_VP8", "S_TEXT/ASS", "S_HDMV/PGS+zlib"]));
    let info = with_file("info", &all, &[]).stdout;
    for expected in ["Matroska, ", "Text, S_TEXT/ASS", "Text, S_HDMV/PGS", "compressed", LINE] {
        assert!(info.contains(expected), "{expected}: {info}");
    }
    let copy = folder.path("d-copy.mkv");
    for (command, options) in [
        ("remux", &[][..]),
        ("repair", &[]),
        ("cut", &["--end", "1"]),
        ("split", &["--max-time", "1"]),
        ("shorten", &["--max-pause", "0.1"]),
    ] {
        let result = to_file(command, &all, &copy, options);
        assert!(result.stderr.is_empty(), "{command}: {result:?}");
        let copy = if command == "split" {
            folder.path("d-copy-001.mkv")
        } else {
            copy.clone()
        };
        let reader = Reader::new_complete(File::open(&copy).unwrap()).unwrap();
        let codecs: Vec<_> = reader
            .header()
            .tracks
            .iter()
            .map(|track| track.codec_id.as_bytes())
            .collect();
        assert_eq!(codecs, [&b"V_VP8"[..], b"S_TEXT/ASS", b"S_HDMV/PGS"], "{command}");
        assert_eq!(reader.attachments()[0].size, 4, "{command}");
        fs::remove_file(copy).unwrap();
    }
    fs::remove_file(all).unwrap();

    let output = folder.path("b.webm");
    to_file("remux", &path, &output, &[]).check_failure(
        1,
        "track 1 (video, V_MPEG4/ISO/AVC), track 3 (audio, A_AAC): use \"--leave-out-tracks\"",
    );
    assert!(!output.exists());
    let result = to_file("remux", &path, &output, &["--leave-out-tracks"]);
    result.check_success();
    let lost = "Left out track 1 (video, V_MPEG4/ISO/AVC)\nLeft out track 3 (audio, A_AAC)\n";
    assert_eq!(result.stdout, format!("{lost}{LOST_FILE}"));
    let reader = Reader::new(File::open(&output).unwrap()).unwrap();
    assert_eq!(reader.header().tracks.len(), 1);

    // No option helps when nothing would be left.
    let path = folder.file("c.mkv", &matroska(&["V_MPEG4/ISO/AVC", "A_AAC"]));
    let output = folder.path("c.webm");
    let result = to_file("remux", &path, &output, &[]);
    result.check_failure(1, "track 1 (video, V_MPEG4/ISO/AVC), track 2 (audio, A_AAC)");
    assert!(!result.stderr.contains("--leave-out-tracks"), "{result:?}");
    to_file("remux", &path, &output, &["--leave-out-tracks"]).check_failure(1, "there is no frame to copy");
    assert_eq!(
        folder.names(),
        ["a.WebM", "a.mkv", "b.mkv", "b.webm", "c.mkv", "copy.mkv"]
    );
}

#[test]
fn compressed_matroska_files_become_the_same_webm() {
    let folder = Folder::new("zlib");
    let copies = [["V_VP8", "S_TEXT/UTF8"], ["V_VP8+zlib", "S_TEXT/UTF8+zlib"]].map(|codecs| {
        let path = folder.file("a.mkv", &matroska(&codecs));
        let output = folder.path("a.webm");
        let result = to_file("remux", &path, &output, &["--force"]);
        result.check_success();
        assert_eq!(
            result.stdout.lines().count(),
            1,
            "only the attached file is lost: {result:?}"
        );
        fs::read(output).unwrap()
    });
    assert!(copies[0] == copies[1]);
}

#[test]
fn damaged_recordings_are_checked_and_repaired() {
    let folder = Folder::new("repair");
    let data = recordings::recording(VideoCodec::Vp8);
    let good = folder.file("good.webm", &data);
    let output = folder.path("out.webm");
    for result in [
        with_file("check", &good, &["--pictures"]),
        to_file("repair", &good, &output, &[]),
    ] {
        result.check_success();
        assert_eq!(result.stdout, "There is no problem.\n");
    }

    // The second cluster is lost.
    let clusters: Vec<_> = (0..data.len())
        .filter(|at| data[*at..].starts_with(b"\x1F\x43\xB6\x75\x01"))
        .collect();
    let mut damaged = data.clone();
    damaged[clusters[1]..clusters[1] + 40].fill(0xFF);
    let path = folder.file("damaged.webm", &damaged);
    let check = with_file("check", &path, &[]);
    assert_eq!((check.code, check.stderr.as_str()), (3, ""), "{check:?}");
    assert!(check.stdout.contains("a part cannot be read, at 0:00:0"), "{check:?}");
    let json = with_file("check", &path, &["--json"]);
    assert_eq!(json.code, 3);
    let start = "{\n  \"version\": 1,\n  \"isDamaged\": true,\n";
    assert!(json.stdout.starts_with(start), "{json:?}");
    assert!(
        json.stdout.contains("{\"kind\": \"damagedData\", \"offset\": "),
        "{json:?}"
    );
    assert_eq!(to_file("repair", &path, &output, &["--json", "--force"]), json);
    with_file("check", &output, &["--pictures"]).check_success();
    let info = with_file("info", &output, &[]).stdout;
    assert!(info.contains("3 key frames"), "{info}");

    // The header is lost.
    let mut damaged = data;
    damaged[..clusters[0]].fill(0);
    let path = folder.file("header.webm", &damaged);
    let check = with_file("check", &path, &[]);
    assert_eq!(check.code, 3, "{check:?}");
    assert!(check.stdout.contains("the header is damaged"), "{check:?}");
    to_file("repair", &path, &output, &["--force"]).check_failure(1, "header.webm\"");
    let options = ["--force", "--header-of", good.to_str().unwrap()];
    let result = to_file("repair", &path, &output, &options);
    assert_eq!((result.code, result.stderr.as_str()), (3, ""), "{result:?}");
    let info = with_file("info", &output, &[]).stdout;
    assert!(info.contains("20 frames, 4 key frames"), "{info}");
    to_file("repair", &path, &good, &options).check_failure(1, "is also an input");

    let path = folder.file("a.mp4", &recordings::recording(VideoCodec::H264));
    with_file("check", &path, &[]).check_failure(1, "cannot be checked: it is not a WebM file");
    to_file("repair", &path, &output, &["--force"]).check_failure(1, "cannot be repaired");
    let path = folder.file("text", b"not a recording");
    with_file("check", &path, &[]).check_failure(1, "cannot read");
}

#[test]
fn damaged_pictures_are_found() {
    let folder = Folder::new("pictures");
    let path = folder.file("a.webm", &rich(None)); // Its frames are not pictures.
    with_file("check", &path, &[]).check_success();
    let output = folder.path("b.webm");
    for result in [
        with_file("check", &path, &["--pictures"]),
        to_file("repair", &path, &output, &["--pictures"]),
    ] {
        assert_eq!(result.code, 3, "{result:?}");
        let expected = "a picture is damaged, at 0:00:00.000";
        assert!(result.stdout.contains(expected), "{result:?}");
    }
    assert!(output.exists());

    // One picture is damaged: it is left out, with those after it up to the next key frame.
    let mut packets = recordings::encode(VideoCodec::Vp8);
    packets[6].data.truncate(4);
    let (header, track) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &packets {
        muxer.write_frame(recordings::frame(track, packet)).unwrap();
    }
    let path = folder.file("c.webm", muxer.finalize().unwrap().get_ref());
    let options = ["--leave-out-pictures", "--force"];
    let result = to_file("repair", &path, &output, &options);
    assert_eq!(result.code, 3, "{result:?}");
    assert!(
        result.stdout.contains("a picture is damaged, at 0:00:01.200"),
        "{result:?}"
    );
    with_file("check", &output, &["--pictures"]).check_success();
    let info = with_file("info", &output, &[]).stdout;
    assert!(info.contains("16 frames, 4 key frames"), "{info}");
}

#[test]
fn encrypted_recordings_can_be_copied() {
    let folder = Folder::new("encrypted-copies");
    let path = folder.file("a.webm", &rich(Some(Encryption::new(b"key"))));
    with_file("check", &path, &["--pictures"]).check_success();
    let output = folder.path("b.webm");
    for (command, options) in [
        ("remux", &["--force"][..]),
        ("cut", &["--start", "1", "--force"]),
        ("repair", &["--pictures", "--force"]),
    ] {
        to_file(command, &path, &output, options).check_success();
        let info = with_file("info", &output, &[]).stdout;
        assert!(
            info.contains("without the key, its frames cannot be read"),
            "{command}: {info}"
        );
        assert!(with_file("events", &output, &[]).stdout.contains("dir\\nexit"));
    }
    to_file("split", &path, &folder.path("part.webm"), &["--max-time", "1"]).check_success();
    let names = ["a.webm", "b.webm", "part-001.webm", "part-002.webm", "part-003.webm"];
    assert_eq!(folder.names(), names);
    let join = |files: &[&str]| {
        let mut args = vec!["join".into(), "--force".into(), "-o".into(), output.clone().into()];
        args.extend(files.iter().map(|name| folder.path(name).into_os_string()));
        run(&args)
    };
    join(&names[2..]).check_success();
    let frames = |path: &Path| {
        let info = with_file("info", path, &[]).stdout;
        let line = info.lines().find(|line| line.contains(" frames, "));
        line.unwrap_or_else(|| panic!("{info}")).to_owned()
    };
    assert_eq!(frames(&output), frames(&path));
    with_file("check", &output, &[]).check_success();
    folder.file("other.webm", &rich(Some(Encryption::new(b"other"))));
    join(&["a.webm", "other.webm"]).check_failure(1, "do not have the same key");

    // This needs the key.
    let picture = folder.path("a.png");
    to_file("picture", &path, &picture, &["--at", "0"]).check_failure(1, "encrypted");
}

const KEY: &str = "2b7e151628aed2a6abf7158809cf4f3c";
const OTHER_KEY: &str = "2b7e151628aed2a6abf7158809cf4f3d";

/// Runs a command that reads a key from its standard input.
fn with_input(args: &[&OsStr], input: &str) -> Result {
    let mut command = cadeau();
    command.args(args);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    // It can end without reading.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().unwrap();
    Result {
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Returns the frames of a file, with their tracks and times.
fn frames_of(path: &Path, cipher: Option<(&[u8], Aes128)>) -> Vec<(u8, u64, Vec<u8>)> {
    let mut reader = Reader::new(File::open(path).unwrap()).unwrap();
    if let Some((id, cipher)) = cipher {
        reader.add_cipher(id, cipher);
    }
    let mut frames = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        frames.push((frame.track.get(), frame.timestamp_ns, frame.data.to_vec()));
    }
    frames
}

#[test]
fn recordings_can_be_encrypted_and_decrypted() {
    let folder = Folder::new("encrypt");
    let path = folder.file("a.webm", &rich(None));
    let key = folder.file("key.txt", format!("{KEY}\r\n").as_bytes());
    let key = key.to_str().unwrap();
    let encrypted = folder.path("b.webm");
    let options = ["--key", key, "--key-id", "00fF"];
    let result = to_file("encrypt", &path, &encrypted, &options);
    result.check_success();
    assert_eq!(result.stdout, "The ID of the key is 00ff\n");

    // The library reads it, and nothing is in clear.
    let bytes = u128::from_str_radix(KEY, 16).unwrap().to_be_bytes();
    let cipher = Aes128::new(&bytes);
    let mut frames = frames_of(&path, None);
    // Encrypted packets of sound have an even size: another byte tells that there is one frame.
    for (.., data) in frames.iter_mut().filter(|(track, ..)| *track == 2) {
        assert_eq!(*data, [252, 255, 254]);
        *data = vec![255, 1, 255, 254];
    }
    assert_eq!(frames_of(&encrypted, Some((&[0, 0xFF], cipher))), frames);
    let data = fs::read(&encrypted).unwrap();
    assert!(!data.windows(7).any(|part| part == b"Notepad"));
    with_file("check", &encrypted, &[]).check_success();
    let info = with_file("info", &encrypted, &[]);
    info.check_success();
    assert_eq!(info.stdout.matches("encrypted, key ID 00ff").count(), 3, "{info:?}");

    // With the key, everything is as before.
    let info = with_file("info", &encrypted, &["--key", key]);
    info.check_success();
    assert!(info.stdout.contains("30 frames, 3 key frames"), "{info:?}");
    let events = with_file("events", &encrypted, &["--key", key]);
    events.check_success();
    check_expected("events.txt", &events.stdout);
    let result = with_file("events", &encrypted, &[]);
    result.check_failure(1, "is encrypted: its key is needed, with \"--key\"");

    let decrypted = folder.path("c.webm");
    to_file("decrypt", &encrypted, &decrypted, &["--key", key]).check_success();
    assert_eq!(frames_of(&decrypted, None), frames);
    let info = |path: &Path| with_file("info", path, &[]).stdout;
    let without_size = |info: String| info.lines().skip(1).map(str::to_owned).collect::<Vec<_>>();
    let expected = info(&path).replace("30 frames, 90 bytes", "30 frames, 120 bytes");
    assert_eq!(without_size(info(&decrypted)), without_size(expected));

    // A key that is not needed changes nothing.
    assert_eq!(with_file("info", &path, &["--key", key]).stdout, info(&path));

    // Without an ID, it is random.
    let ids: Vec<_> = (0..2)
        .map(|_| to_file("encrypt", &path, &encrypted, &["--key", key, "--force"]).stdout)
        .collect();
    assert_ne!(ids[0], ids[1]);
    assert_eq!(ids[0].trim_end().len(), "The ID of the key is ".len() + 32);
}

#[test]
fn wrong_keys_are_errors() {
    let folder = Folder::new("wrong-keys");
    let clear = folder.file("clear.webm", &rich(None));
    let key = folder.file("key", KEY.as_bytes());
    let other = folder.file("other", OTHER_KEY.as_bytes());
    let bad = folder.file("bad", b"password");
    let [key, other, bad] = [&key, &other, &bad].map(|path| path.to_str().unwrap());
    let path = folder.path("a.webm");
    to_file("encrypt", &clear, &path, &["--key", key]).check_success();
    let names = folder.names();

    let output = folder.path("b.webm");
    let wrong = "the key of track 1 is wrong";
    // The events alone would not tell it.
    for command in ["info", "events"] {
        with_file(command, &path, &["--key", other]).check_failure(1, wrong);
    }
    for (command, input, options, message) in [
        ("decrypt", &path, &["--key", other][..], wrong),
        ("decrypt", &clear, &["--key", key], "is not encrypted"),
        ("decrypt", &path, &["--key", bad], "does not have a key"),
        ("encrypt", &path, &["--key", other], "with \"--old-key\""),
        ("encrypt", &path, &["--key", other, "--old-key", other], wrong),
        (
            "encrypt",
            &clear,
            &["--key", key, "--old-key", other],
            "is not encrypted",
        ),
        ("events", &path, &["--key", other], wrong),
        ("shorten", &path, &[], "encrypted"),
        ("still", &path, &[], "its key is needed, with \"--key\""),
        ("still", &path, &["--key", other], wrong),
    ] {
        to_file(command, input, &output, options).check_failure(1, message);
    }
    // The key itself must not be an argument, nor in the message.
    let result = to_file("decrypt", &path, &output, &["--key", KEY]);
    result.check_failure(1, "\"--key\" needs the name of a file that has the key, not the key");
    assert!(!result.stderr.contains(KEY));
    // No option can replace the file of a key.
    for command in ["encrypt", "decrypt", "events"] {
        let input = if command == "encrypt" { &clear } else { &path };
        let result = to_file(command, input, Path::new(key), &["--key", key, "--force"]);
        result.check_failure(1, "is also an input");
    }
    to_file("encrypt", &clear, &output, &["--key", key, "--scheme", "cenc"])
        .check_failure(2, "\"--scheme\" is only for MP4 files");
    assert_eq!(folder.names(), names);
}

#[test]
fn mp4_recordings_can_be_encrypted_and_decrypted() {
    let folder = Folder::new("encrypt-mp4");
    let path = folder.file("a.mp4", &recordings::recording(VideoCodec::H264));
    let key = folder.file("key", KEY.as_bytes());
    let other = folder.file("other", OTHER_KEY.as_bytes());
    let [key, other] = [&key, &other].map(|path| path.to_str().unwrap());
    let [encrypted, changed, decrypted] = ["b.mp4", "c.mp4", "d.mp4"].map(|name| folder.path(name));
    let packets = |path: &Path| {
        let mut reader = xmf_mp4::file::Reader::new(File::open(path).unwrap()).unwrap();
        let mut packets = Vec::new();
        while let Some(packet) = reader.next_packet().unwrap() {
            packets.push((packet.presentation_ns, packet.is_encrypted, packet.data.to_vec()));
        }
        packets
    };

    let id = "00112233445566778899aabbccddeeff";
    for scheme in ["cenc", "cbcs"] {
        let options = ["--key", key, "--key-id", id, "--scheme", scheme, "--force"];
        let result = to_file("encrypt", &path, &encrypted, &options);
        result.check_success();
        assert_eq!(result.stdout, format!("The ID of the key is {id}\n"));
        assert!(packets(&encrypted).iter().all(|packet| packet.1));
        let info = with_file("info", &encrypted, &[]);
        info.check_success();
        assert!(info.stdout.contains(&format!("encrypted, key ID {id}")), "{info:?}");

        let options = ["--key", other, "--old-key", key, "--force"];
        let result = to_file("encrypt", &encrypted, &changed, &options);
        result.check_success();
        // Without an ID, it is random.
        assert_eq!(result.stdout.trim_end().len(), "The ID of the key is ".len() + 32);
        assert!(!result.stdout.contains(id));
        to_file("decrypt", &changed, &decrypted, &["--key", other, "--force"]).check_success();
        assert_eq!(packets(&decrypted), packets(&path));
    }

    let output = folder.path("e.mp4");
    for (command, input, options, code, message) in [
        ("decrypt", &path, &["--key", key][..], 1, "is not encrypted"),
        (
            "encrypt",
            &path,
            &["--key", key, "--old-key", key],
            1,
            "is not encrypted",
        ),
        ("encrypt", &encrypted, &["--key", other], 1, "with \"--old-key\""),
        (
            "encrypt",
            &path,
            &["--key", key, "--key-id", "00ff"],
            2,
            "32 hexadecimal digits",
        ),
        (
            "encrypt",
            &path,
            &["--key", key, "--scheme", "aes"],
            2,
            "\"cenc\" or \"cbcs\"",
        ),
        ("encrypt", &path, &["--key", key, "--force"], 1, "is also an input"),
    ] {
        let output = if options.contains(&"--force") {
            Path::new(key)
        } else {
            &output
        };
        to_file(command, input, output, options).check_failure(code, message);
    }
    assert!(!output.exists());
}

#[test]
fn keys_can_come_from_the_standard_input() {
    let folder = Folder::new("key-input");
    let clear = folder.file("clear.webm", &rich(None));
    let [path, changed] = ["a.webm", "b.webm"].map(|name| folder.path(name));
    let other = folder.file("other", OTHER_KEY.as_bytes());
    let args = |command: &'static str, input: &PathBuf, output: &PathBuf, others: &[&str]| {
        let mut args = vec![
            command.into(),
            input.clone().into_os_string(),
            "-o".into(),
            output.into(),
        ];
        args.extend(others.iter().map(|other| std::ffi::OsString::from(*other)));
        args
    };
    let run_with = |args: Vec<std::ffi::OsString>, input: &str| {
        let args: Vec<_> = args.iter().map(|arg| arg.as_os_str()).collect();
        with_input(&args, input)
    };
    run_with(args("encrypt", &clear, &path, &["--key", "-"]), &format!("{KEY}\n")).check_success();
    // The new key is in a file, and the old one comes from another program.
    let other = other.to_str().unwrap();
    let options = ["--key", other, "--old-key", "-", "--key-id", "01"];
    run_with(args("encrypt", &path, &changed, &options), KEY).check_success();
    let events = with_file("events", &changed, &["--key", other]);
    events.check_success();
    check_expected("events.txt", &events.stdout);

    let result = run_with(args("encrypt", &path, &changed, &["--key", "-", "--old-key", "-"]), KEY);
    result.check_failure(2, "can only give one key");
    let result = run_with(args("decrypt", &path, &folder.path("c"), &["--key", "-"]), "");
    result.check_failure(1, "the standard input does not have a key");
}

#[test]
fn pictures_of_encrypted_recordings_need_the_key() {
    let folder = Folder::new("encrypted-pictures");
    let key = folder.file("key", KEY.as_bytes());
    let other = folder.file("other", OTHER_KEY.as_bytes());
    let [key, other] = [&key, &other].map(|path| path.to_str().unwrap());
    let (path, picture) = (folder.path("b.webm"), folder.path("c.png"));
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1] {
        let clear = folder.file("a.webm", &recordings::recording(codec));
        to_file("encrypt", &clear, &path, &["--key", key, "--force"]).check_success();
        let options = ["--at", "1.4", "--force", "--key", key];
        to_file("picture", &path, &picture, &options).check_success();
        assert!(is_picture(&picture, 7), "{codec}");
        for command in ["picture", "thumbnails"] {
            let place = if command == "picture" { "--at" } else { "--count" };
            let output = folder.path("d.png");
            let result = to_file(command, &path, &output, &[place, "1"]);
            result.check_failure(1, "is encrypted: its key is needed, with \"--key\"");
            let result = to_file(command, &path, &output, &[place, "1", "--key", other]);
            result.check_failure(1, "the key of track 1 is wrong");
        }
        let options = ["--count", "2", "--force", "--key", key];
        to_file("thumbnails", &path, &picture, &options).check_success();
        assert!(folder.names().contains(&"c-002.png".to_owned()));
        assert!(!folder.names().iter().any(|name| name.starts_with('d')));
    }
}

/// WebM recording whose pictures can be decoded, with everything else that it can have.
fn full(codec: VideoCodec) -> Vec<u8> {
    let packets = recordings::encode(codec);
    let (mut header, video) = recordings::webm_header(codec, &packets[0].data);
    let mut sound = Track::audio(CodecId::Opus, 48_000.0, 2);
    sound.codec_private = Some(b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0".to_vec());
    let sound = header.add_track(sound).unwrap();
    let mut events = Track::text(TextKind::Metadata);
    events.name = Some(b"Events".to_vec());
    let events = header.add_track(events).unwrap();
    header.title = Some("Title".into());
    header.tags = vec![Tag::new("USER", "alice")];
    header.chapters = vec![Chapter::new(0, "Start"), Chapter::new(3000 * MS, "End")];
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (packet, index) in packets.iter().zip(0..) {
        muxer.write_frame(recordings::frame(video, packet)).unwrap();
        let mut frame = recordings::frame(sound, packet);
        let data = [0xFC, b'S', index];
        (frame.is_keyframe, frame.data) = (true, &data);
        muxer.write_frame(frame).unwrap();
        let text = format!("text {index}");
        muxer
            .write_text(events, packet.time_ns, None, &TextCue::new(&text))
            .unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

/// Checks the picture at a time, which can be a little different after it was encoded again.
#[track_caller]
fn check_picture(folder: &Folder, path: &Path, time: &str, expected: impl Fn(usize, usize) -> u8) {
    let output = folder.path("check.bmp");
    to_file("picture", path, &output, &["--at", time]).check_success();
    let image = Image::load_file(&output).unwrap();
    fs::remove_file(&output).unwrap();
    let width = image.width() as usize;
    assert_eq!((image.width(), image.height()), (recordings::WIDTH, recordings::HEIGHT));
    for (index, pixel) in image.data().chunks_exact(4).enumerate() {
        let (x, y) = (index % width, index / width);
        let expected = expected(x, y);
        assert!(
            pixel[0].abs_diff(expected) <= 12,
            "{time}, {x}, {y}: {pixel:?}, {expected}"
        );
    }
}

#[test]
fn recordings_can_have_another_codec() {
    let folder = Folder::new("convert");
    let names = ["vp8", "vp9", "av1", "h264"];
    for (codec, from) in recordings::codecs().zip(names) {
        let path = folder.file("a", &recordings::recording(codec));
        for (to, name) in [
            ("vp8", "b.webm"),
            ("vp9", "b.webm"),
            ("av1", "b.webm"),
            ("vp8", "b.mp4"),
            ("vp9", "b.mp4"),
            ("av1", "b.m4v"),
            ("h264", "b.mp4"),
            ("av1", "b.mkv"),
            ("h264", "b.mkv"),
        ] {
            let output = folder.path(name);
            let result = to_file("convert", &path, &output, &["--codec", to, "--force"]);
            result.check_success();
            assert_eq!(result.stdout, "", "{from} to {to}");
            let info = with_file("info", &output, &["--json"]).stdout;
            let codec = if (to, name) == ("h264", "b.mkv") {
                "V_MPEG4/ISO/AVC"
            } else {
                to
            };
            assert!(
                info.contains(&format!("\"codec\": \"{codec}\"")),
                "{from} to {to}: {info}"
            );
            let is_mp4 = fs::read(&output).unwrap()[4..8] == *b"ftyp";
            let is_matroska = info.contains("\"container\": \"matroska\"");
            let kind = (is_mp4, is_matroska);
            let expected = (name.contains(".m4v") || name.contains(".mp4"), name == "b.mkv");
            assert_eq!(kind, expected, "{from} to {to}, {name}");
            check_picture(&folder, &output, "1.4", |_, _| recordings::level(7));
            check_picture(&folder, &output, "3.8", |_, _| recordings::level(19));
        }
    }

    // The option is for other names.
    let path = folder.file("a", &recordings::recording(VideoCodec::Vp8));
    let output = folder.path("other");
    for (options, is_mp4) in [
        (&["--codec", "vp9"][..], false),
        (&["--codec", "h264"], true),
        (&["--format", "mp4"], true),
        (&["--format", "MP4", "--codec", "vp9"], true),
        (&["--format", "webm", "--codec", "av1"], false),
        (&["--format", "mkv"], false),
    ] {
        to_file("convert", &path, &output, &[options, &["--force"]].concat()).check_success();
        assert_eq!(fs::read(&output).unwrap()[4..8] == *b"ftyp", is_mp4, "{options:?}");
    }

    // What the copy cannot have is told, even if there is an error later.
    let path = folder.file("full.webm", &full(VideoCodec::Vp8));
    let result = to_file("convert", &path, &folder.path("av1.mp4"), &["--codec", "av1"]);
    result.check_success();
    assert_eq!(result.stdout, "The copy will not have:\n  the chapters\n");
    let result = to_file("convert", &path, &folder.path("full.mp4"), &[]);
    result.check_success();
    assert_eq!(result.stdout, "The copy will not have:\n  the chapters\n");
    let texts = |path: &Path| {
        let events = with_file("events", path, &[]).stdout;
        let texts = events.lines().filter_map(|line| line.rsplit_once("text "));
        texts.map(|(_, text)| text.to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(texts(&folder.path("full.mp4")), texts(&path));
    let info = with_file("info", &folder.path("full.mp4"), &[]).stdout;
    assert!(
        info.contains("Opus") && info.contains("alice") && info.contains("Title"),
        "{info}"
    );
    let mut header = recordings::webm_header(VideoCodec::Vp8, &[]).0;
    header.add_track(Track::audio(CodecId::Vorbis, 48_000.0, 2)).unwrap();
    header.add_track(Track::text(TextKind::Subtitles)).unwrap();
    let track = header.track_number(0).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &recordings::encode(VideoCodec::Vp8) {
        muxer.write_frame(recordings::frame(track, packet)).unwrap();
    }
    let other = folder.file("other.webm", muxer.finalize().unwrap().get_ref());
    let result = to_file("convert", &other, &folder.path("other.mp4"), &[]);
    result.check_success();
    let lost = "The copy will not have:\n  the sound\n  the events, subtitles and other texts\n";
    assert_eq!(result.stdout, lost);
    let output = folder.path("copy.webm");
    let result = to_file("convert", &path, &output, &["--codec", "VP9", "--quality", "10"]);
    result.check_success();
    let one = folder.path("one-thread.webm");
    let options = ["--codec", "vp9", "--quality", "10", "--threads", "1"];
    to_file("convert", &path, &one, &options).check_success();
    assert!(fs::read(&one).unwrap() == fs::read(&output).unwrap());
    assert_eq!(result.stdout, "");
    assert_eq!(
        with_file("events", &output, &["--csv"]),
        with_file("events", &path, &["--csv"])
    );
    to_file("convert", &path, &output, &["--codec", "vp9"]).check_failure(1, "copy.webm\" exists");
    to_file("convert", &path, &path, &["--codec", "vp9", "--force"]).check_failure(1, "is also an input");

    // A damaged picture.
    let mut packets = recordings::encode(VideoCodec::Vp8);
    packets[19].data.truncate(4);
    let (header, track) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &packets {
        muxer.write_frame(recordings::frame(track, packet)).unwrap();
    }
    let path = folder.file("damaged.webm", muxer.finalize().unwrap().get_ref());
    let result = to_file("convert", &path, &folder.path("damaged.mp4"), &[]);
    assert_eq!((result.code, result.stderr.as_str()), (3, ""), "{result:?}");
    assert!(result.stdout.starts_with("Left out 1 damaged picture:"), "{result:?}");
}

#[test]
fn areas_texts_and_tags_can_be_hidden() {
    const BLACK: u8 = 0;
    let folder = Folder::new("hide");
    let area = "40x20+16+32@1-1.5";
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1] {
        let path = folder.file("a.webm", &full(codec));
        let output = folder.path("b.webm");
        let result = to_file("hide", &path, &output, &["--area", area, "--force"]);
        result.check_success();
        // 100 ms before the area, there is the picture of 0.8 s, whose group starts at 0 s.
        let expected = concat!(
            "Hid 1 area, and checked the copy. Encoded again: 10 pictures.\n",
            "The copy still has:\n",
            "  the pictures where something else changed\n",
            "  22 texts (events, subtitles and chapters), 4 at the time of an area: \"--texts\" removes those of a time\n",
            "  the title and the tags: \"--tags\" removes them\n",
            "  the names of the tracks\n",
            "  the sound: \"--silence\" makes a time silent\n",
        );
        assert_eq!(result.stdout, expected, "{codec}");
        check_picture(&folder, &output, "0.6", |_, _| recordings::level(3));
        for (time, index) in [("0.8", 4), ("1", 5), ("1.4", 7)] {
            check_picture(&folder, &output, time, |x, y| {
                // Encoders change what is just around it.
                let is_hidden = (16..56).contains(&x) && (32..52).contains(&y);
                if is_hidden {
                    BLACK
                } else {
                    recordings::level(index)
                }
            });
        }
        check_picture(&folder, &output, "1.6", |_, _| recordings::level(8));

        let options = [
            "--area", area, "--area", "2x2+0+0", "--texts", "1-1.5", "--texts", "3-", "--tags",
        ];
        let result = to_file("hide", &path, &output, &[&options[..], &["--force"]].concat());
        result.check_success();
        assert!(result.stdout.starts_with("Hid 2 areas"), "{result:?}");
        assert!(!result.stdout.contains("--tags"), "{result:?}");
        let events = with_file("events", &output, &[]).stdout;
        let numbers: Vec<_> = events.lines().filter_map(|line| line.split("text ").nth(1)).collect();
        assert_eq!(
            numbers,
            ["0", "1", "2", "3", "4", "8", "9", "10", "11", "12", "13", "14"]
        );
        let info = with_file("info", &output, &[]).stdout;
        assert!(
            !info.contains("alice") && !info.contains("Title") && !info.contains("End"),
            "{info}"
        );
    }

    let path = folder.file("a.mp4", &recordings::recording(VideoCodec::H264));
    let output = folder.path("b.mp4");
    let result = to_file("hide", &path, &output, &["--area", area]);
    result.check_success();
    assert_eq!(result.stdout.lines().count(), 3, "{result:?}");
    check_picture(&folder, &output, "3", |_, _| recordings::level(15));

    // An MP4 file with sound, events and tags.
    let webm = folder.file("a.webm", &full(VideoCodec::Vp8));
    to_file("convert", &webm, &path, &["--force"]).check_success();
    let result = to_file("hide", &path, &output, &["--area", area, "--force"]);
    result.check_success();
    // Events last one second in MP4: those from 0 to 1.4 s are there during the area, or during the 100 ms before.
    let expected = concat!(
        "Hid 1 area, and checked the copy. Encoded again: 4 pictures.\n",
        "The copy still has:\n",
        "  the pictures where something else changed\n",
        "  20 texts (events, subtitles and chapters), 8 at the time of an area: \"--texts\" removes those of a time\n",
        "  the title and the tags: \"--tags\" removes them\n",
        "  the sound: \"--silence\" makes a time silent\n",
    );
    assert_eq!(result.stdout, expected);
    let options = ["--area", area, "--texts", "all", "--tags", "--force"];
    let result = to_file("hide", &path, &output, &options);
    result.check_success();
    let expected = concat!(
        "Hid 1 area, and checked the copy. Encoded again: 4 pictures.\n",
        "The copy still has:\n",
        "  the pictures where something else changed\n",
        "  the sound: \"--silence\" makes a time silent\n",
    );
    assert_eq!(result.stdout, expected);

    let output = folder.path("c.mp4");
    for (option, value, message) in [
        ("--area", "40x20+130+0", "which have 160x96 pixels"),
        ("--area", "0x20+0+0", "\"0x20+0+0\" is not an area of the pictures"),
        ("--area", "4x2+0+0@5-6", "is after the end of the recording"),
        ("--texts", "9-", "\"9-\" is after the end of the recording"),
        ("--silence", "9-", "\"9-\" is after the end of the recording"),
    ] {
        to_file("hide", &path, &output, &[option, value]).check_failure(1, message);
    }
    assert_eq!(folder.names(), ["a.mp4", "a.webm", "b.mp4", "b.webm"]);
}

/// An encrypted recording is decrypted before, and the copy can be encrypted again.
#[test]
fn removed_texts_of_encrypted_recordings_are_nowhere() {
    let folder = Folder::new("hide-encrypted");
    let key = folder.file("key", KEY.as_bytes());
    let key = ["--key", key.to_str().unwrap()];
    let cipher = Aes128::new(&u128::from_str_radix(KEY, 16).unwrap().to_be_bytes());
    let check = |path: &Path| check_event_list(File::open(path).unwrap()).unwrap();
    let listed = |path: &Path| {
        let mut reader = Reader::new(File::open(path).unwrap()).unwrap();
        let encryption = reader.header().tracks[0].encryption.clone().unwrap();
        reader.add_cipher(&encryption.key_id, cipher.clone());
        let mut events = reader.event_list().unwrap().unwrap();
        let mut texts = Vec::new();
        while let Some(packet) = reader.next_event(&mut events).unwrap() {
            let text = String::from_utf8(packet.frame.data.to_vec()).unwrap();
            texts.push(text.trim_start().to_owned());
        }
        texts
    };
    for list in event_lists::List::ALL {
        let set_cipher = |muxer: &mut Muxer<Cursor<Vec<u8>>>| muxer.set_cipher(cipher.clone(), 1).unwrap();
        let encrypted = folder.file("a.webm", &event_lists::recording(list, Some(&set_cipher)));
        assert_eq!(
            check(&encrypted) == EventListCheck::Right,
            list == event_lists::List::Right
        );
        // A player shows this list, even if it is wrong.
        let expected: &[&str] = match list {
            event_lists::List::Right => &["event0", "event1", "event2", "event3"],
            event_lists::List::OtherTexts => &["other0", "other1", "other2", "other3"],
            event_lists::List::OneMore => &["event0", "event1", "event2", "missing", "event3"],
        };
        assert_eq!(listed(&encrypted), expected);
        let [clear, hidden, output] = ["b.webm", "c.webm", "d.webm"].map(|name| folder.path(name));
        let texts = ["--texts", "2.2-2.3"];
        to_file("hide", &encrypted, &hidden, &texts).check_failure(1, "is encrypted: use \"cadeau decrypt\" before");
        to_file("decrypt", &encrypted, &clear, &key).check_success();
        to_file("hide", &clear, &hidden, &texts).check_success();
        to_file("encrypt", &hidden, &output, &key).check_success();

        let counts = |path: &Path| {
            let data = fs::read(path).unwrap();
            event_lists::TEXTS.map(|text| {
                data.windows(text.len())
                    .filter(|bytes| *bytes == text.as_bytes())
                    .count()
            })
        };
        // Each text is between the pictures and in the list. The wrong list does not come back.
        assert_eq!(counts(&clear), [2, 2, 2, 2, 0, 0, 0, 0, 0], "{list:?}");
        assert_eq!(counts(&hidden), [2, 2, 0, 2, 0, 0, 0, 0, 0], "{list:?}");
        assert_eq!(counts(&output), [0; 9], "{list:?}");
        assert_eq!([&hidden, &output].map(|path| check(path)), [EventListCheck::Right; 2]);

        assert_eq!(listed(&output), ["event0", "event1", "event3"]);
        for path in [&clear, &hidden, &output] {
            fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn a_time_can_be_silent() {
    let folder = Folder::new("silence");
    let webm = folder.file("a.webm", &full(VideoCodec::Vp8));
    let mp4 = folder.path("a.mp4");
    to_file("convert", &webm, &mp4, &[]).check_success();
    // There is a packet each 200 ms.
    let packets = |path: &Path| {
        let file = fs::read(path).unwrap();
        let has = |index: u8| file.windows(3).any(|bytes| bytes == [0xFC, b'S', index]);
        (0..20).filter(|index| has(*index)).collect::<Vec<_>>()
    };
    for input in [&webm, &mp4] {
        assert_eq!(packets(input), Vec::from_iter(0..20));
        let output = folder.path("b").with_extension(input.extension().unwrap());
        let options = ["--silence", "1-1.5", "--silence", "3-", "--tags"];
        let result = to_file("hide", input, &output, &options);
        result.check_success();
        let copy = "The copy still has:\n  all the pictures\n";
        assert!(result.stdout.starts_with(copy), "{result:?}");
        let sound = "  the sound of the times that are not silent\n";
        assert!(result.stdout.ends_with(sound), "{result:?}");
        assert_eq!(packets(&output), [0, 1, 2, 3, 4, 8, 9, 10, 11, 12, 13, 14]);
    }
}

#[test]
fn matroska_files_keep_the_other_tracks() {
    let folder = Folder::new("convert-matroska");
    let packets = recordings::encode(VideoCodec::Vp8);
    let (mut header, video) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    let mut sound = Track::audio(CodecId::from(b"A_AAC".to_vec()), 48_000.0, 2);
    sound.codec_private = Some(vec![0x11, 0x90]);
    let sound = header.add_track(sound).unwrap();
    let text = header.add_track(Track::srt()).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &packets {
        muxer.write_frame(recordings::frame(video, packet)).unwrap();
        for track in [sound, text] {
            let mut other = Packet::new(recordings::frame(track, packet));
            other.frame.is_keyframe = true;
            other.frame.data = b"text";
            other.duration_ns = Some(20 * MS).filter(|_| track == text);
            muxer.write_packet(other).unwrap();
        }
    }
    let input = folder.file("a.mkv", muxer.finalize().unwrap().get_ref());
    let output = folder.path("b.mkv");
    let result = to_file("convert", &input, &output, &[]);
    result.check_success();
    assert_eq!(result.stdout, "");
    let info = with_file("info", &output, &[]).stdout;
    for expected in ["Matroska", "V_MPEG4/ISO/AVC", "A_AAC", "S_TEXT/UTF8"] {
        assert!(info.contains(expected), "{info}");
    }
    let result = to_file("convert", &output, &folder.path("b.mp4"), &[]);
    result.check_success();
    let lost = "The copy will not have:\n  the sound\n  the events, subtitles and other texts\n";
    assert_eq!(result.stdout, lost);

    // The copy of "hide" is a Matroska file too, without the subtitles.
    let hidden = folder.path("hidden.mkv");
    let options = ["--area", "32x32+0+0@0-1", "--drop-tracks"];
    to_file("hide", &output, &hidden, &options).check_success();
    let info = with_file("info", &hidden, &[]).stdout;
    assert!(
        info.contains("Matroska") && info.contains("AAC") && !info.contains("S_TEXT/UTF8"),
        "{info}"
    );
}

#[test]
fn some_recordings_must_be_copied_before() {
    let folder = Folder::new("before");
    let key = folder.file("key", KEY.as_bytes());
    let clear = folder.file("clear.webm", &full(VideoCodec::Vp8));
    let encrypted = folder.path("encrypted.webm");
    to_file("encrypt", &clear, &encrypted, &["--key", key.to_str().unwrap()]).check_success();
    let matroska = folder.file("a.mkv", &matroska(&["V_VP8", "A_AAC", "S_TEXT/UTF8"]));
    let output = folder.path("b.webm");
    for (command, options) in [("convert", &["--codec", "vp8"][..]), ("hide", &["--tags"])] {
        to_file(command, &encrypted, &output, options).check_failure(1, "is encrypted: use \"cadeau decrypt\" before");
    }
    to_file("convert", &matroska, &output, &["--codec", "vp8"])
        .check_failure(1, "sound that WebM files cannot have, in A_AAC");
    to_file("hide", &matroska, &output, &["--tags"]).check_failure(1, "\"--drop-tracks\" leaves them out");
    let (mut header, track) = recordings::webm_header(VideoCodec::Vp8, &[]);
    header.tracks[0].video_settings_mut().unwrap().has_alpha = true;
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    let packets = recordings::encode(VideoCodec::Vp8);
    let layers = recordings::encode_with(VideoCodec::Vp8, |_, _, _| 100);
    for (packet, layer) in packets.iter().zip(layers) {
        let addition = BlockAddition {
            id: 1,
            data: layer.data,
        };
        let mut packet = Packet::new(recordings::frame(track, packet));
        packet.additions = slice::from_ref(&addition);
        muxer.write_packet(packet).unwrap();
    }
    let transparent = folder.file("clear.webm", muxer.finalize().unwrap().get_ref());
    let area = ["--area", "32x32+0+0"];
    let message = "clear.webm\": the pictures are transparent: \"--drop-transparency\" makes them opaque";
    to_file("hide", &transparent, &output, &area).check_failure(1, message);
    assert_eq!(folder.names(), ["a.mkv", "clear.webm", "encrypted.webm", "key"]);
    let options = [&area[..], &["--drop-transparency"]].concat();
    to_file("hide", &transparent, &output, &options).check_success();
}

#[test]
fn pauses_get_shorter() {
    let folder = Folder::new("shorten");
    // The same picture for 5 seconds, then another one.
    let packets = recordings::encode(VideoCodec::Vp8);
    let (header, track) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for index in 0..30 {
        let mut frame = recordings::frame(track, &packets[if index < 25 { 0 } else { 5 }]);
        frame.timestamp_ns = index * 200 * MS;
        muxer.write_frame(frame).unwrap();
    }
    let path = folder.file("a.webm", muxer.finalize().unwrap().get_ref());
    let output = folder.path("b.webm");
    let result = to_file("shorten", &path, &output, &["--max-pause", "2"]);
    result.check_success();
    assert_eq!(result.stdout, "Removed 0:00:03.000 from 1 pause.\n");
    let picture = folder.path("a.png");
    to_file("picture", &output, &picture, &["--at", "2.1"]).check_success();
    assert!(is_picture(&picture, 5));

    let result = to_file("shorten", &path, &output, &["--json", "--force", "--quiet-sound"]);
    result.check_success();
    let start = "{\n  \"version\": 1,\n  \"removedNs\": 4000000000,\n  \"removed\": [\n    {\"startNs\": ";
    assert!(result.stdout.starts_with(start), "{result:?}");

    // All its pictures change.
    let path = folder.file("c.webm", &recordings::recording(VideoCodec::Vp9));
    let result = to_file("shorten", &path, &output, &["--force"]);
    result.check_success();
    assert_eq!(result.stdout, "Copied everything: there is no pause to shorten.\n");

    let path = folder.file("d.webm", &rich(Some(Encryption::new(b"key"))));
    to_file("shorten", &path, &output, &["--force"]).check_failure(1, "encrypted");
    let path = folder.file("e.mp4", &recordings::recording(VideoCodec::H264));
    to_file("shorten", &path, &output, &["--force"]).check_failure(1, "it is not a WebM file");
}

#[test]
fn still_parts_are_found() {
    let folder = Folder::new("still-parts");
    // Another picture at the start, at 1 second and at 5 seconds.
    let packets = recordings::encode(VideoCodec::Vp8);
    let (header, track) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for index in 0..30 {
        let packet = &packets[match index {
            0..=4 => 0,
            5..=24 => 5,
            _ => 10,
        }];
        let mut frame = recordings::frame(track, packet);
        frame.timestamp_ns = index * 200 * MS;
        muxer.write_frame(frame).unwrap();
    }
    let path = folder.file("a.webm", muxer.finalize().unwrap().get_ref());
    let result = with_file("still", &path, &[]);
    result.check_success();
    let expected = "0:00:01.000 - 0:00:05.000  0:00:04.000\n1 still part, 0:00:04.000 in all\n";
    assert_eq!(result.stdout, expected);

    let json = with_file("still", &path, &["--json", "--min-time", "0.9"]);
    json.check_success();
    let expected = concat!(
        "{\n  \"version\": 1,\n  \"stillNs\": 5000000000,\n  \"still\": [\n",
        "    {\"startNs\": 0, \"endNs\": 1000000000},\n",
        "    {\"startNs\": 1000000000, \"endNs\": 5000000000}\n  ],\n",
        "  \"unknown\": []\n}\n",
    );
    assert_eq!(json.stdout, expected);
    let output = folder.path("a.json");
    let options = ["--json", "--min-time", "0.9"];
    let result = to_file("still", &path, &output, &options);
    result.check_success();
    assert_eq!(
        (result.stdout, fs::read_to_string(&output).unwrap()),
        (String::new(), json.stdout)
    );
    to_file("still", &path, &output, &options).check_failure(1, "exists");
    to_file("still", &path, &path, &["--force"]).check_failure(1, "is also an input");

    let key = folder.file("key", KEY.as_bytes());
    let key = key.to_str().unwrap();
    let encrypted = folder.path("b.webm");
    to_file("encrypt", &path, &encrypted, &["--key", key]).check_success();
    let result = with_file("still", &encrypted, &["--key", key]);
    result.check_success();
    assert_eq!(result, with_file("still", &path, &[]));

    let result = with_file("still", &path, &["--min-time", "10"]);
    result.check_success();
    assert_eq!(result.stdout, "There is no still part.\n");
    // A key is not needed here, and MP4 files work too.
    let path = folder.file("c.mp4", &recordings::recording(VideoCodec::H264));
    let result = with_file("still", &path, &["--key", key]);
    result.check_success();
    assert_eq!(result.stdout, "There is no still part.\n");
}

#[test]
fn what_cannot_be_decoded_is_not_still() {
    let folder = Folder::new("still-unknown");
    // Nothing happens for more than 2 seconds in these pictures, as far as the file tells.
    let path = folder.file("a.webm", &rich(None));
    let result = with_file("still", &path, &["--json", "--min-time", "0.2"]);
    assert_eq!(result.code, 3, "{result:?}");
    let expected =
        "  \"stillNs\": 0,\n  \"still\": [],\n  \"unknown\": [\n    {\"startNs\": 0, \"endNs\": 2900000000}\n  ]\n}\n";
    assert!(result.stdout.ends_with(expected), "{result:?}");
    let message = "cannot be decoded from 0:00:00.000 to 0:00:02.900: this is not counted as still";
    assert!(result.stderr.contains(message), "{result:?}");
}

#[test]
fn thumbnails_are_small_pictures() {
    let folder = Folder::new("thumbnails");
    for codec in recordings::codecs() {
        let path = folder.file("a", &recordings::recording(codec));
        let output = folder.path("b.png");
        // There is a key frame each second.
        let result = to_file("thumbnails", &path, &output, &["--every", "1", "--force"]);
        result.check_success();
        assert_eq!(result.stdout.lines().count(), 4, "{result:?}");
        assert!(result
            .stdout
            .lines()
            .nth(1)
            .unwrap()
            .ends_with("b-002.png  0:00:01.000  160x96"));
        for number in 1..=4 {
            let picture = folder.path(format!("b-00{number}.png"));
            assert!(is_picture(&picture, (number - 1) * 5), "{codec} {number}");
        }
    }
    let path = folder.path("a");
    let output = folder.path("c.jpg");
    let options = ["--count", "2", "--max-side", "80", "--json"];
    let result = to_file("thumbnails", &path, &output, &options);
    result.check_success();
    let expected = concat!(
        "    {\"number\": 1, \"askedNs\": 1000000000, \"timeNs\": 1000000000, \"width\": 80, \"height\": 48},\n",
        "    {\"number\": 2, \"askedNs\": 3000000000, \"timeNs\": 3000000000, \"width\": 80, \"height\": 48}\n",
    );
    assert!(result.stdout.contains(expected), "{result:?}");
    let image = Image::load_file(folder.path("c-002.jpg")).unwrap();
    assert_eq!((image.width(), image.height()), (80, 48));

    // One of the names exists: nothing is made.
    fs::remove_file(folder.path("c-001.jpg")).unwrap();
    to_file("thumbnails", &path, &output, &options).check_failure(1, "c-002.jpg");
    assert!(!folder
        .names()
        .iter()
        .any(|name| name == "c-001.jpg" || name.ends_with(".part")));
    let options = ["--every", "0.001"];
    to_file("thumbnails", &path, &output, &options).check_failure(2, "more than 999 pictures");

    // The second key frame is damaged.
    let mut packets = recordings::encode(VideoCodec::Vp8);
    packets[5].data.truncate(4);
    let (header, track) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &packets {
        muxer.write_frame(recordings::frame(track, packet)).unwrap();
    }
    let path = folder.file("d", muxer.finalize().unwrap().get_ref());
    let output = folder.path("d.bmp");
    let result = to_file("thumbnails", &path, &output, &["--every", "1"]);
    assert_eq!((result.code, result.stderr.as_str()), (3, ""), "{result:?}");
    assert!(
        result.stdout.contains("No picture at 0:00:01.000: failed to decode"),
        "{result:?}"
    );
    assert!(is_picture(&folder.path("d-003.bmp"), 10));
    assert!(!folder.path("d-002.bmp").exists());

    let path = folder.file("bad.webm", &rich(None)); // Its frames are not pictures.
    let output = folder.path("e.png");
    to_file("thumbnails", &path, &output, &["--count", "3"]).check_failure(1, "cannot read");
}

/// Tells whether an image is the picture of this index of a recording.
fn is_picture(path: &Path, index: u8) -> bool {
    let image = Image::load_file(path).unwrap();
    assert_eq!((image.width(), image.height()), (recordings::WIDTH, recordings::HEIGHT));
    let level = recordings::level(index);
    image.data().iter().step_by(4).all(|blue| blue.abs_diff(level) <= 3)
}

#[test]
fn pictures_are_those_of_the_time() {
    let folder = Folder::new("picture");
    for codec in recordings::codecs() {
        let path = folder.file("a", &recordings::recording(codec));
        for (time, options, index, printed) in [
            ("0", &[][..], 0, "0:00:00.000"),
            ("0:02.3", &[], 11, "0:00:02.200"),
            ("2.3", &["--key-frame"], 10, "0:00:02.000"),
            ("1:00:00", &[], 19, "0:00:03.800"),
        ] {
            let output = folder.path("a.png");
            let options = [&["--at", time, "--force"], options].concat();
            let result = to_file("picture", &path, &output, &options);
            result.check_success();
            assert_eq!(result.stdout, format!("Saved the picture at {printed}, 160x96\n"));
            assert!(is_picture(&output, index), "{codec} {time}");
        }
    }
    let path = folder.path("a");
    for name in ["b.bmp", "b.WebP", "b.png", "b.jpg", "b.jpeg", "b.avif"] {
        let output = folder.path(name);
        to_file("picture", &path, &output, &["--at", "1"]).check_success();
        assert!(is_picture(&output, 5));
        let format = ImageFormat::from_path(&output).unwrap();
        assert!(Image::decode(&fs::read(&output).unwrap(), format).is_ok());
    }
    for name in ["c.webp", "c.jpg", "c.avif"] {
        let output = folder.path(name);
        to_file("picture", &path, &output, &["--at", "1", "--quality", "50"]).check_success();
        assert!(is_picture(&output, 5), "{name}");
    }
    let size = |name| fs::read(folder.path(name)).unwrap().len();
    assert!(size("c.jpg") < size("b.jpg"));
    assert!(size("c.avif") < size("b.avif"));

    // The frames of this file are not pictures.
    let path = folder.file("bad.webm", &rich(None));
    let output = folder.path("d.png");
    to_file("picture", &path, &output, &["--at", "0"]).check_failure(1, "cannot read");
    assert!(!folder.names().iter().any(|name| name.starts_with("d.png")));
}

#[test]
fn cuts_start_at_key_frames() {
    let folder = Folder::new("cut");
    let path = folder.file("a.webm", &rich(None));
    let output = folder.path("b.webm");
    let result = to_file("cut", &path, &output, &["--start", "1", "--end", "0:02"]);
    result.check_success();
    let expected =
        "Copied 0:00:00.800 to 0:00:02.000. What comes before 0:00:01.000 is needed to show the next pictures.\n";
    assert_eq!(result.stdout, expected);
    let info = with_file("info", &output, &["--json"]).stdout;
    assert!(info.contains("\"height\": 480, \"frames\": 12, "), "{info}");
    let events = with_file("events", &output, &[]).stdout;
    assert_eq!(events, "0:00:00.700  command  dir\\nexit\n");

    let result = to_file("cut", &path, &output, &["--end", "0.5", "--json", "--force"]);
    result.check_success();
    assert_eq!(
        result.stdout,
        "{\"version\": 1, \"startNs\": 0, \"endNs\": 500000000}\n"
    );
    let result = to_file("cut", &path, &output, &["--start", "2", "--force"]);
    result.check_success();
    assert_eq!(result.stdout, "Copied 0:00:02.000 to 0:00:02.900.\n");
}

#[test]
fn cuts_can_start_in_a_long_still_part() {
    let folder = Folder::new("still");
    // Nothing changes from 1.2 to 30 seconds.
    let packets = recordings::encode(VideoCodec::Vp8);
    let (header, track) = recordings::webm_header(VideoCodec::Vp8, &packets[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (index, packet) in packets.iter().enumerate() {
        let mut frame = recordings::frame(track, packet);
        if index > 6 {
            frame.timestamp_ns += 28_600 * MS;
        }
        muxer.write_frame(frame).unwrap();
    }
    let path = folder.file("a.webm", muxer.finalize().unwrap().get_ref());
    let output = folder.path("b.webm");
    let result = to_file("cut", &path, &output, &["--start", "20"]);
    result.check_success();
    // Two pictures are needed: the key frame and the next one.
    let expected =
        "Copied 0:00:19.980 to 0:00:32.400. What comes before 0:00:20.000 is needed to show the next pictures.\n";
    assert_eq!(result.stdout, expected);
    for (time, index) in [("0", 5), ("0.02", 6), ("10", 6), ("10.1", 7)] {
        let picture = folder.path("a.png");
        to_file("picture", &output, &picture, &["--at", time, "--force"]).check_success();
        assert!(is_picture(&picture, index), "{time}");
    }
}

#[test]
fn split_files_can_be_joined() {
    let folder = Folder::new("split");
    let path = folder.file("a.webm", &recordings::recording(VideoCodec::Vp8));
    let output = folder.path("part.webm");
    let result = to_file("split", &path, &output, &["--max-time", "1.5"]);
    result.check_success();
    let names = [
        "a.webm",
        "part-001.webm",
        "part-002.webm",
        "part-003.webm",
        "part-004.webm",
    ];
    assert_eq!(folder.names(), names);
    let lines: Vec<_> = result.stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{result:?}");
    assert!(
        lines[1].ends_with("part-002.webm  0:00:01.000 to 0:00:02.000"),
        "{result:?}"
    );

    let parts = names[1..].iter().map(|name| folder.path(name));
    let joined = folder.path("joined.webm");
    let mut args = vec!["join".into(), "-o".into(), joined.clone().into_os_string()];
    args.extend(parts.map(PathBuf::into_os_string));
    let result = run(&args);
    result.check_success();
    let starts: Vec<_> = result
        .stdout
        .lines()
        .map(|line| line.split("  ").next().unwrap())
        .collect();
    assert_eq!(starts, ["0:00:00.000", "0:00:01.000", "0:00:02.000", "0:00:03.000"]);
    assert!(with_file("info", &joined, &[])
        .stdout
        .contains("20 frames, 4 key frames"));

    args.extend(["--json", "--force"].map(Into::into));
    let result = run(&args);
    result.check_success();
    check_expected("join.json", &result.stdout);

    // A key frame every second is not enough.
    let result = to_file("split", &path, &output, &["--max-time", "0.5", "--force"]);
    assert_eq!(
        result
            .stdout
            .matches("  longer than asked: no key frame before\n")
            .count(),
        4,
        "{result:?}"
    );
    let options = ["--max-size", "1KB", "--max-time", "0.5", "--force", "--json"];
    let result = to_file("split", &path, &output, &options);
    assert_eq!(result.stdout.matches("\"isOverLimit\": true}").count(), 4, "{result:?}");
    let result = to_file("split", &path, &output, &["--max-size", "1GiB", "--force"]);
    assert_eq!(result.stdout.lines().count(), 1);
}

#[test]
fn split_leaves_nothing_after_an_error() {
    let folder = Folder::new("split-error");
    let path = folder.file("a.webm", &recordings::recording(VideoCodec::Vp8));
    folder.file("part-003.webm", b"old");
    let result = to_file("split", &path, &folder.path("part.webm"), &["--max-time", "1.5"]);
    result.check_failure(1, "part-003.webm\" exists");
    assert_eq!(folder.names(), ["a.webm", "part-003.webm"]);
    assert_eq!(fs::read(folder.path("part-003.webm")).unwrap(), b"old");
}

#[test]
fn wrong_recordings_are_not_joined() {
    let folder = Folder::new("join");
    folder.file("a.webm", &recordings::recording(VideoCodec::Vp8));
    folder.file("b.webm", &recordings::recording(VideoCodec::Vp9));
    folder.file("c.mp4", &recordings::recording(VideoCodec::H264));
    folder.file("d.webm", b"\x1A\x45\xDF\xA3 nothing");
    for (names, message) in [
        (
            ["a.webm", "b.webm"],
            "b.webm\" to those before: the video codec is not the same",
        ),
        (
            ["a.webm", "c.mp4"],
            "c.mp4\" to those before: one is in WebM and the other in MP4",
        ),
        (["a.webm", "d.webm"], "cannot read \""),
        (["a.webm", "e.webm"], "e.webm\": "),
    ] {
        let output = folder.path("out.webm");
        let mut args = vec!["join".into(), "-o".into(), output.into_os_string()];
        args.extend(names.map(|name| folder.path(name).into_os_string()));
        run(args).check_failure(1, message);
    }
    let output = folder.path("out");
    let webm = folder.path("a.webm");
    to_file("cut", &webm, &output, &["--start", "1", "--exact"]).check_failure(2, "\"--exact\" is only for MP4 files");
    for option in [&["--tracks", "1"][..], &["--fragments"]] {
        to_file("remux", &webm, &output, option).check_failure(2, "are only for MP4 files");
    }
    assert_eq!(folder.names(), ["a.webm", "b.webm", "c.mp4", "d.webm"]);
}

#[test]
fn mp4_files_are_cut_joined_and_split() {
    let folder = Folder::new("mp4-edit");
    let path = folder.file("a.mp4", &recordings::recording(VideoCodec::H264));
    let output = folder.path("cut.mp4");
    let result = to_file("cut", &path, &output, &["--start", "1.5", "--end", "2.5"]);
    result.check_success();
    let expected =
        "Copied 0:00:01.000 to 0:00:02.500. What comes before 0:00:01.500 is needed to show the next pictures.\n";
    assert_eq!(result.stdout, expected);
    let options = ["--start", "1.5", "--end", "2.5", "--exact", "--force"];
    let result = to_file("cut", &path, &output, &options);
    result.check_success();
    assert_eq!(result.stdout, "Copied 0:00:01.500 to 0:00:02.500.\n");
    let info = with_file("info", &output, &[]).stdout;
    assert!(info.contains("0:00:01.000"), "{info}");
    to_file("cut", &path, &output, &["--start", "9", "--force"]).check_failure(1, "cannot copy");
    fs::remove_file(&output).unwrap();

    let result = to_file("split", &path, &folder.path("part.mp4"), &["--max-time", "1.5"]);
    result.check_success();
    let names = ["a.mp4", "part-001.mp4", "part-002.mp4", "part-003.mp4", "part-004.mp4"];
    assert_eq!(folder.names(), names);
    assert_eq!(result.stdout.lines().count(), 4, "{result:?}");
    let joined = folder.path("joined.mp4");
    let mut args = vec!["join".into(), "-o".into(), joined.clone().into_os_string()];
    args.extend(names[1..].iter().map(|name| folder.path(name).into_os_string()));
    let result = run(&args);
    result.check_success();
    assert_eq!(result.stdout.lines().count(), 4, "{result:?}");
    let info = with_file("info", &joined, &[]).stdout;
    assert!(info.contains("20 frames, 4 key frames"), "{info}");
    for index in [0, 7, 19] {
        let picture = folder.path("a.png");
        let time = format!("{}.{}", index / 5, index % 5 * 2);
        to_file("picture", &joined, &picture, &["--at", &time, "--force"]).check_success();
        assert!(is_picture(&picture, index), "{index}");
    }
}

#[test]
fn tracks_of_mp4_files_are_copied() {
    let packets = recordings::encode(VideoCodec::H264);
    let mut header = xmf_mp4::MovieHeader::new(xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264));
    header.audio = Some(xmf_mp4::AudioTrack::opus(
        *b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0",
    ));
    let mut muxer = xmf_mp4::Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &packets {
        let frame = xmf_mp4::Frame::video(packet.time_ns, packet.is_key_frame, &packet.data);
        muxer.write_frame(frame).unwrap();
        let sound = xmf_mp4::Frame::audio(packet.time_ns, &[0xFC, 1, 2]);
        muxer.write_frame(sound).unwrap();
    }
    let folder = Folder::new("mp4-tracks");
    let path = folder.file("a.mp4", &muxer.finalize_at(4_000_000_000).unwrap().into_inner());
    let output = folder.path("b.mp4");
    to_file("remux", &path, &output, &["--tracks", "2"]).check_success();
    let info = with_file("info", &output, &[]).stdout;
    assert!(info.contains("Opus") && !info.contains("H.264"), "{info}");
    to_file("remux", &path, &output, &["--fragments", "--force"]).check_success();
    let data = fs::read(&output).unwrap();
    assert!(data.windows(4).any(|bytes| bytes == b"moof"));
    let info = with_file("info", &output, &[]).stdout;
    assert!(info.contains("20 frames, 4 key frames"), "{info}");
    to_file("remux", &path, &output, &["--tracks", "9", "--force"]).check_failure(1, "cannot copy");
    to_file("remux", &path, &output, &["--tracks", "1,b", "--force"]).check_failure(2, "such as 1 or 1,3");
}

/// On the other systems, the shell does it.
#[cfg(windows)]
#[test]
fn patterns_are_expanded() {
    let folder = Folder::new("pattern");
    let data = recordings::recording(VideoCodec::Vp8);
    folder.file("Part-2.webm", &data);
    folder.file("part-1.webm", &data);
    let output = folder.path("out.webm");
    let result = to_file("join", &folder.path("part-*.webm"), &output, &[]);
    result.check_success();
    let names: Vec<_> = result.stdout.lines().map(|line| &line[line.len() - 11..]).collect();
    assert_eq!(names, ["part-1.webm", "Part-2.webm"]);
    to_file("join", &folder.path("*.avi"), &output, &["--force"]).check_failure(1, "there is no file");
    // The output of the last time matches too.
    to_file("join", &folder.path("*.webm"), &output, &["--force"]).check_failure(1, "is also an input");
}

#[test]
fn files_are_not_lost() {
    let folder = Folder::new("outputs");
    let data = rich(None);
    let path = folder.file("a.webm", &data);
    let output = folder.file("b.webm", b"old");
    for command in ["remux", "events"] {
        to_file(command, &path, &output, &[]).check_failure(1, "b.webm\" exists: use \"--force\" to replace it");
        assert_eq!(fs::read(&output).unwrap(), b"old");
        to_file(command, &path, &path, &["--force"]).check_failure(1, "is also an input");
        assert!(fs::read(&path).unwrap() == data);
        to_file(command, &path, &folder.path("none/b"), &[]).check_failure(1, "cannot write");
        to_file(command, &path, &folder.0, &["--force"]).check_failure(1, "exists and is not a file");
    }
    // The input is read before the output changes.
    let bad = folder.file("bad.webm", b"\x1A\x45\xDF\xA3 nothing");
    to_file("remux", &bad, &output, &["--force"]).check_failure(1, "cannot read");
    assert_eq!(fs::read(&output).unwrap(), b"old");
    assert_eq!(folder.names(), ["a.webm", "b.webm", "bad.webm"]);

    let part = folder.file("b.webm.part", b"other");
    to_file("remux", &path, &output, &["--force"]).check_failure(1, "b.webm.part\" exists: delete it");
    assert_eq!(fs::read(&part).unwrap(), b"other");
    fs::remove_file(&part).unwrap();

    to_file("remux", &path, &output, &["--force"]).check_success();
    assert_eq!(
        Reader::new(File::open(&output).unwrap()).unwrap().header().tracks.len(),
        3
    );
    assert_eq!(folder.names(), ["a.webm", "b.webm", "bad.webm"]);
}

#[test]
fn wrong_files_give_errors() {
    let folder = Folder::new("wrong");
    let none = folder.path("none\u{202E}.webm");
    for command in ["info", "events"] {
        with_file(command, &none, &[]).check_failure(1, "none\\u{202e}.webm\": ");
        with_file(command, &folder.file("empty", b""), &[]).check_failure(1, "the file is too short");
        with_file(command, &folder.file("text", b"not a recording"), &[]).check_failure(1, "neither WebM nor MP4");
        with_file(command, &folder.0, &[]).check_failure(1, "cannot read");
    }
}

#[test]
fn wrong_command_lines_give_errors() {
    run::<&str>([]).check_failure(2, "a command is needed (see \"cadeau --help\")");
    run(["inof"]).check_failure(2, "unknown command \"inof\"");
    for (args, message) in [
        (&["info"][..], "a file is needed (see \"cadeau info --help\")"),
        (&["info", "a", "b"], "one file too many: \"b\""),
        (&["info", "a", "--csv"], "unknown option \"--csv\""),
        (&["events", "a", "--csv", "--json"], "cannot be together"),
        (&["events", "a", "-o"], "option \"-o\" needs a value"),
        (&["remux", "a"], "the output is needed, with \"-o\""),
        (&["verify", "a"], "the public key is needed, with \"--public-key\""),
        (&["remux", "a", "b"], "one file too many"),
        (&["picture", "a", "-o", "b.png"], "the time is needed"),
        (
            &["picture", "a", "-o", "b.png", "--at", "1:60"],
            "\"1:60\" is not a time such as",
        ),
        (
            &["picture", "a", "-o", "b.gif", "--at", "1"],
            "must end with .png, .jpg, .webp, .avif or .bmp",
        ),
        (
            &["picture", "a", "-o", "b.png", "--at", "1", "--quality", "5"],
            "only JPEG, WebP and AVIF have a quality",
        ),
        (
            &["picture", "a", "-o", "b.webp", "--at", "1", "--quality", "101"],
            "from 0 to 100",
        ),
        (
            &["picture", "a", "-o", "b.jpg", "--at", "1", "--quality", "101"],
            "from 0 to 100",
        ),
        (
            &["picture", "a", "-o", "b.avif", "--at", "1", "--quality", "101"],
            "from 0 to 100",
        ),
        (
            &["repair", "a", "-o", "b", "--pictures", "--leave-out-pictures"],
            "cannot be together",
        ),
        (&["cut", "a", "-o", "b"], "\"--start\" or \"--end\" is needed"),
        (
            &["cut", "a", "-o", "b", "--start", "2", "--end", "1"],
            "the end must be after the start",
        ),
        (&["repair", "a"], "the output is needed"),
        (&["shorten", "a", "-o", "b", "--max-pause", "0"], "cannot be 0"),
        (&["still", "a", "--min-time", "0"], "cannot be 0"),
        (
            &["thumbnails", "a", "-o", "b.png"],
            "\"--count\" or \"--every\" is needed",
        ),
        (&["thumbnails", "a", "-o", "b.png", "--count", "1000"], "from 1 to 999"),
        (&["thumbnails", "a", "-o", "b.png", "--every", "0"], "cannot be 0"),
        (&["thumbnails", "a", "-o", "b", "--count", "3"], "must end with"),
        (&["join", "-o", "b", "a"], "two files or more are needed"),
        (&["join", "a", "b"], "the output is needed"),
        (&["split", "a", "-o", "b"], "\"--max-time\" or \"--max-size\" is needed"),
        (
            &["split", "a", "-o", "b", "--max-size", "500"],
            "a size is a number and its unit",
        ),
        (&["split", "a", "-o", "b", "--max-time", "0"], "a limit cannot be 0"),
        (
            &["convert", "a", "-o", "b.webm"],
            "the codec is needed, with \"--codec\"",
        ),
        (
            &["convert", "a", "-o", "b", "--codec", "vp7"],
            "\"vp7\" is not one of the codecs",
        ),
        (
            &["convert", "a", "-o", "b.MP4", "--codec", "AV1", "--format", "webm"],
            "the name of the output ends as the one of another format",
        ),
        (
            &["convert", "a", "-o", "b", "--codec", "av1", "--format", "avi"],
            "\"avi\" is not one of the formats: webm, mp4 and mkv",
        ),
        (
            &["convert", "a", "-o", "b", "--codec", "h264", "--format", "webm"],
            "WebM files cannot have H.264: use a name that ends with .mp4 or .mkv, or another codec",
        ),
        (
            &["convert", "a", "-o", "b.webm", "--codec", "h264"],
            "WebM files cannot have H.264: use a name that ends with .mp4 or .mkv, or another codec",
        ),
        (&["convert", "a", "-o", "b.mp4", "--quality", "0"], "from 1 to 10"),
        (&["convert", "a", "-o", "b.mp4", "--quality", "11"], "from 1 to 10"),
        (&["convert", "a", "-o", "b.mp4", "--threads", "9"], "from 1 to 8"),
        (&["convert", "a", "-o", "b.mp4", "--threads", "-1"], "from 1 to 8"),
        (
            &["hide", "a", "-o", "b"],
            "\"--area\", \"--texts\", \"--silence\" or \"--tags\" is needed",
        ),
        (
            &["hide", "a", "-o", "b", "--area", "1x2+3+4", "--area", "1,2"],
            "\"1,2\" is not an area such as",
        ),
        (&["hide", "a", "-o", "b", "--texts", "5"], "\"5\" is not a time such as"),
        (
            &["hide", "a", "-o", "b", "--silence", "5"],
            "\"5\" is not a time such as",
        ),
        (&["encrypt", "a", "-o", "b"], "the key is needed, with \"--key\""),
        (&["decrypt", "a", "-o", "b"], "the key is needed, with \"--key\""),
        (&["encrypt", "a", "-o", "b", "--key-id", "123"], "two for each byte"),
        (&["encrypt", "a", "-o", "b", "--key-id", ""], "two for each byte"),
    ] {
        run(args).check_failure(2, message);
    }
}

#[test]
fn help_is_for_each_command() {
    for command in [
        "info",
        "events",
        "picture",
        "cut",
        "join",
        "split",
        "remux",
        "check",
        "repair",
        "thumbnails",
        "still",
        "shorten",
        "convert",
        "hide",
        "encrypt",
        "decrypt",
        "verify",
        "edit",
        "extract",
    ] {
        let help = run([command, "--help"]);
        help.check_success();
        assert!(help.stdout.contains(&format!("Usage: cadeau {command} FILE")));
        assert_eq!(run([command, "a", "-h"]), help);
        assert!(run(["--help"]).stdout.contains(&format!("\n  {command} ")));
        // Consoles have 80 columns.
        assert!(help.stdout.is_ascii() && help.stdout.lines().all(|line| line.len() < 80));
    }
    run(["--help"]).check_success();
    assert!(run(["--help"]).stdout.lines().all(|line| line.len() < 80));
    assert!(run(["--version"]).stdout.starts_with("cadeau "));
}

fn signing_key() -> SigningKey {
    SigningKey::new(&[7; 32]).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    Finished,
    Interrupted,
}

/// Signed recording of 20 pictures, one each second, with events. There is a signature at 10 s, and one at the end.
fn signed(codec: VideoCodec, ending: Ending) -> Vec<u8> {
    signed_with(codec, ending, None)
}

/// Same as [`signed`], encrypted if there is a key.
fn signed_with(codec: VideoCodec, ending: Ending, cipher: Option<Aes128>) -> Vec<u8> {
    let packets = recordings::encode(codec);
    let (mut header, video) = recordings::webm_header(codec, &packets[0].data);
    let events = header.add_track(Track::text(TextKind::Metadata)).unwrap();
    for track in &mut header.tracks {
        track.encryption = cipher.is_some().then(|| Encryption::new([1]));
    }
    header.tags = vec![Tag::new("USER", "alice")];
    header.add_track(Track::signatures()).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    if let Some(cipher) = cipher {
        muxer.set_cipher(cipher, 5).unwrap();
    }
    muxer.set_signer(signing_key()).unwrap();
    for packet in &packets {
        let mut frame = recordings::frame(video, packet);
        frame.timestamp_ns *= 5;
        let time_ns = frame.timestamp_ns;
        muxer.write_frame(frame).unwrap();
        muxer.write_text(events, time_ns, None, &TextCue::new("a")).unwrap();
    }
    match ending {
        Ending::Finished => muxer.finalize().unwrap().into_inner(),
        Ending::Interrupted => muxer.get_mut().get_ref().clone(),
    }
}

#[test]
fn signatures_are_checked() {
    let folder = Folder::new("verify");
    let key = folder.file("key", signing_key().public_key());
    let digits = signing_key().public_key().map(|byte| format!("{byte:02X}")).concat();
    let hex = folder.file("hex", format!("{digits}\r\n").as_bytes());
    let other = SigningKey::new(&[8; 32]).unwrap();
    let other = folder.file("other", other.public_key());
    let never_set = folder.file("zeros", &[0; 32]);
    let verify = |path: &Path, key: &Path| with_file("verify", path, &["--public-key", key.to_str().unwrap()]);
    let check = |path: &Path, key: &Path, code: i32, message: &str| {
        let result = verify(path, key);
        assert_eq!((result.code, result.stderr.as_str()), (code, ""), "{result:?}");
        assert!(result.stdout.starts_with(message), "{result:?}");
        assert_eq!(result.stdout.lines().count(), 1, "{result:?}");
    };

    for codec in [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1] {
        let data = signed(codec, Ending::Finished);
        let path = folder.file("a.webm", &data);
        let complete = "Complete and unchanged: all of it is signed with this key, up to its end at 0:00:19";
        check(&path, &key, 0, complete);
        check(&path, &hex, 0, complete);
        check(&path, &other, 6, "Wrong: ");
        check(&path, &never_set, 6, "Wrong: ");

        // The name of the user is signed too.
        let mut changed = data.clone();
        let at = data.windows(5).position(|bytes| bytes == b"alice").unwrap();
        changed[at] = b'A';
        check(&folder.file("changed.webm", &changed), &key, 6, "Wrong: ");
        let mut changed = data.clone();
        changed[data.len() / 2] ^= 1;
        check(&folder.file("changed.webm", &changed), &key, 6, "Wrong: ");

        let path = folder.file("live.webm", &signed(codec, Ending::Interrupted));
        let missing = "The end is missing. It is unchanged up to 0:00:10";
        check(&path, &key, 4, missing);
        check(&path, &other, 6, "Wrong: ");
        // The repaired copy proves the same.
        let repaired = folder.path("repaired.webm");
        let result = to_file("repair", &path, &repaired, &["--force"]);
        assert_eq!((result.code, result.stderr.as_str()), (0, ""), "{result:?}");
        check(&repaired, &key, 4, missing);
    }

    let path = folder.file("unsigned.webm", &recordings::recording(VideoCodec::Vp8));
    check(&path, &key, 5, "Not signed: nothing is proven.");
    let path = folder.file("a.mp4", &recordings::recording(VideoCodec::H264));
    verify(&path, &key).check_failure(1, "cannot be verified: it is not a WebM file");
    verify(&folder.path("b.webm"), &key).check_failure(1, "cannot read");
    let path = folder.path("a.webm");
    let short = folder.file("short", KEY.as_bytes().split_at(30).0);
    verify(&path, &short).check_failure(1, "does not have a key, which is 64 hexadecimal digits or 32 bytes");
    verify(&path, digits.as_ref()).check_failure(1, "\"--public-key\" needs the name of a file that has the key");
    let args = ["verify", path.to_str().unwrap(), "--public-key", "-"].map(OsStr::new);
    with_input(&args, &digits).check_success();
}

#[test]
fn encrypted_recordings_can_be_signed() {
    let folder = Folder::new("verify-encrypted");
    let public_key = folder.file("public", signing_key().public_key());
    let public_key = ["--public-key", public_key.to_str().unwrap()];
    let key = folder.file("key", KEY.as_bytes());
    let key = key.to_str().unwrap();
    let cipher = Aes128::new(&u128::from_str_radix(KEY, 16).unwrap().to_be_bytes());
    for codec in [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1] {
        // The key of the encryption is not needed.
        let live = signed_with(codec, Ending::Interrupted, Some(cipher.clone()));
        let result = with_file("verify", &folder.file("live.webm", &live), &public_key);
        assert_eq!((result.code, result.stderr.as_str()), (4, ""), "{codec}: {result:?}");
        let mut data = signed_with(codec, Ending::Finished, Some(cipher.clone()));
        let path = folder.file("a.webm", &data);
        with_file("verify", &path, &public_key).check_success();
        let middle = data.len() / 2;
        data[middle] ^= 1;
        let result = with_file("verify", &folder.file("changed.webm", &data), &public_key);
        assert_eq!((result.code, result.stderr.as_str()), (6, ""), "{codec}: {result:?}");
        for options in [&[][..], &["--key", key]] {
            let info = with_file("info", &path, options);
            info.check_success();
            assert!(
                info.stdout.contains("\nSignatures   2, not checked"),
                "{codec}: {info:?}"
            );
            assert_eq!(
                info.stdout.matches("encrypted, key ID 01").count(),
                2,
                "{codec}: {info:?}"
            );
        }

        let note = format!(
            "cadeau: note: the copy will not have the signatures of \"{}\", so keep this file to prove what it shows\n",
            path.display()
        );
        let output = folder.path("b.webm");
        for (command, options) in [
            ("decrypt", &["--key", key, "--force"][..]),
            ("encrypt", &["--key", key, "--old-key", key, "--force"]),
        ] {
            let result = to_file(command, &path, &output, options);
            assert_eq!(
                (result.code, result.stderr.as_str()),
                (0, note.as_str()),
                "{command}: {result:?}"
            );
            assert_eq!(with_file("verify", &output, &public_key).code, 5, "{codec} {command}");
            let picture = folder.path("c.bmp");
            to_file("picture", &output, &picture, &["--at", "7", "--key", key, "--force"]).check_success();
            assert!(is_picture(&picture, 7), "{codec} {command}");
        }
    }
}

/// Nobody reads what the command prints, but its exit code must still tell that the recording is wrong.
#[test]
fn a_closed_pipe_does_not_make_a_recording_right() {
    let folder = Folder::new("verify-pipe");
    let key = folder.file("key", signing_key().public_key());
    let complete = folder.file("a.webm", &signed(VideoCodec::Vp8, Ending::Finished));
    let missing = folder.file("b.webm", &signed(VideoCodec::Vp8, Ending::Interrupted));
    let not_signed = folder.file("c.webm", &recordings::recording(VideoCodec::Vp8));
    let mut data = fs::read(&complete).unwrap();
    let middle = data.len() / 2;
    data[middle] ^= 1;
    let changed = folder.file("d.webm", &data);
    for (path, code) in [(complete, 0), (missing, 4), (not_signed, 5), (changed, 6)] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut command = cadeau();
        command.arg("verify").arg(&path).arg("--public-key").arg(&key);
        let output = command.stdout(writer).stderr(Stdio::piped()).output().unwrap();
        assert_eq!((output.status.code(), output.stderr.as_slice()), (Some(code), &b""[..]));
    }
}

#[test]
fn copies_tell_that_they_lose_the_signatures() {
    let folder = Folder::new("signed-copies");
    let encryption_key = folder.file("key", KEY.as_bytes());
    let encryption_key = encryption_key.to_str().unwrap();
    let path = folder.file("a.webm", &signed(VideoCodec::Vp8, Ending::Finished));
    let not_signed = folder.file("b.webm", &recordings::recording(VideoCodec::Vp8));
    let output = folder.path("c.webm");
    let note = format!(
        "cadeau: note: the copy will not have the signatures of \"{}\", so keep this file to prove what it shows\n",
        path.display()
    );

    let info = with_file("info", &path, &[]).stdout;
    assert!(
        info.contains("\nSignatures   2, not checked: \"cadeau verify\" does it\n"),
        "{info}"
    );
    assert!(with_file("info", &path, &["--json"])
        .stdout
        .contains("\"uncheckedSignatures\": 2"));
    assert!(!with_file("info", &not_signed, &[]).stdout.contains("Signatures"));

    for (command, options) in [
        ("cut", &["--start", "2"][..]),
        ("cut", &["--start", "2", "--json"]),
        ("shorten", &[]),
        ("split", &["--max-time", "10"]),
        ("remux", &[]),
        ("hide", &["--tags"]),
        ("encrypt", &["--key", encryption_key]),
    ] {
        for (path, note) in [(&path, note.as_str()), (&not_signed, "")] {
            let result = to_file(command, path, &output, &[options, &["--force"]].concat());
            assert_eq!(
                (result.code, result.stderr.as_str()),
                (0, note),
                "{command}: {result:?}"
            );
        }
        // An error for the name of the copy comes before. A split recording has other names.
        if command != "split" {
            let result = to_file(command, &path, &path, &[options, &["--force"]].concat());
            assert_eq!(
                (result.code, result.stderr.lines().count()),
                (1, 1),
                "{command}: {result:?}"
            );
            assert!(!result.stderr.contains("signatures"), "{command}: {result:?}");
        }
    }
    let join = |first: &Path, second: &Path| {
        let args = [OsStr::new("join"), first.as_ref(), second.as_ref()];
        run(args
            .into_iter()
            .chain(["-o".as_ref(), output.as_ref(), "--force".as_ref()]))
    };
    assert_eq!(join(&path, &path).stderr, note.repeat(2));
    assert_eq!(join(&not_signed, &not_signed).stderr, "");

    let result = to_file("convert", &path, &output, &["--codec", "vp9", "--force"]);
    result.check_success();
    assert_eq!(result.stdout, "The copy will not have:\n  the signatures\n");
    let info = with_file("info", &output, &["--json"]).stdout;
    assert!(info.contains("\"uncheckedSignatures\": 0"), "{info}");
}

#[test]
fn a_closed_pipe_is_not_an_error() {
    let folder = Folder::new("pipe");
    let mut header = SegmentHeader::new("test");
    let events = header.add_track(Track::text(TextKind::Metadata)).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for index in 0..20_000 {
        let cue = TextCue::new("a text that is long enough to fill the pipe");
        muxer.write_text(events, index * MS, None, &cue).unwrap();
    }
    let path = folder.file("a.webm", &muxer.finalize().unwrap().into_inner());
    let mut child = cadeau()
        .arg("events")
        .arg(&path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut start = [0; 100];
    child.stdout.take().unwrap().read_exact(&mut start).unwrap(); // Then it is closed.
    let output = child.wait_with_output().unwrap();
    assert_eq!((output.status.code(), output.stderr.as_slice()), (Some(0), &b""[..]));
}

#[cfg(target_os = "linux")]
#[test]
fn names_can_be_any_bytes() {
    use std::os::unix::ffi::OsStrExt;

    let folder = Folder::new("names");
    let path = folder.file(OsStr::from_bytes(b"a\xFF\x1B.webm"), &rich(None));
    let output = folder.path(OsStr::from_bytes(b"b\xFE.webm"));
    to_file("remux", &path, &output, &[]).check_success();
    assert!(output.exists());
    to_file("remux", &path, &output, &[]).check_failure(1, "b\u{FFFD}.webm\" exists");
    to_file("remux", &output, &output, &["--force"]).check_failure(1, "is also an input");
}

/// Changes files in many ways. The program must end with one of its codes. `CADEAU_FUZZ_COUNT` gives the number of files.
#[test]
fn damaged_files_are_harmless() {
    let folder = Folder::new("fuzz");
    let count: u32 = std::env::var("CADEAU_FUZZ_COUNT").map_or(10, |count| count.parse().unwrap());
    let keys = Folder::new("fuzz-key");
    let key = keys.file("key", KEY.as_bytes());
    let key = key.to_str().unwrap();
    let encrypt = |data: &[u8]| {
        let (path, output) = (keys.file("clear", data), keys.path("encrypted"));
        to_file("encrypt", &path, &output, &["--key", key, "--key-id", "01", "--force"]).check_success();
        fs::read(output).unwrap()
    };
    let files = [
        rich(None),
        recordings::recording(VideoCodec::Vp8),
        recordings::recording(VideoCodec::H264),
        encrypt(&rich(None)),
        encrypt(&recordings::recording(VideoCodec::Vp8)),
        matroska(&["V_VP8", "S_TEXT/UTF8", "A_AAC"]),
        matroska(&["V_VP8+zlib", "S_TEXT/UTF8+zlib"]),
        signed(VideoCodec::Vp8, Ending::Finished),
        signed(VideoCodec::Vp8, Ending::Interrupted),
    ];
    let public_key = keys.file("public", signing_key().public_key());
    let public_key = public_key.to_str().unwrap();
    let mut state = 1u64;
    let mut random = |end: usize| {
        state = state
            .wrapping_mul(0x5851_F42D_4C95_7F2D)
            .wrapping_add(0x1405_7B7E_F767_814F);
        usize::try_from(state >> 33).unwrap() % end
    };
    for round in 0..count {
        let mut data = files[random(files.len())].clone();
        for _ in 0..=random(6) {
            let at = random(data.len());
            match random(4) {
                0 => data[at] = u8::try_from(random(256)).unwrap(),
                1 => data[at] ^= 1 << random(8),
                2 => data.truncate(at.max(1)),
                _ => drop(data.drain(at..(at + 1 + random(40)).min(data.len()))),
            }
            if data.is_empty() {
                data.push(0);
            }
        }
        let path = folder.file("a", &data);
        let result = with_file("verify", &path, &["--public-key", public_key]);
        assert!(matches!(result.code, 0 | 1 | 4 | 5 | 6), "{round}: {result:?}");
        assert_eq!(result.code == 1, result.stdout.is_empty(), "{round}: {result:?}");
        for (command, options) in [
            ("info", &["--json"][..]),
            ("info", &["--key", key]),
            ("events", &["--csv"]),
            ("events", &["--csv", "--key", key]),
            ("check", &["--pictures"]),
        ] {
            let result = with_file(command, &path, options);
            assert!(matches!(result.code, 0 | 1 | 3), "{round} {command}: {result:?}");
            assert_eq!(
                result.code == 1,
                result.stdout.is_empty() && !result.stderr.is_empty(),
                "{round}: {result:?}"
            );
            assert!(!result
                .stdout
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\r' | '\n')));
        }
        for (command, options) in [
            ("remux", &[][..]),
            ("remux", &["--leave-out-tracks"]),
            ("picture", &["--at", "1.5", "--key", key]),
            ("cut", &["--start", "1", "--end", "2"]),
            ("split", &["--max-time", "1"]),
            ("repair", &["--pictures"]),
            ("shorten", &[]),
            ("thumbnails", &["--count", "3", "--key", key]),
            ("encrypt", &["--key", key]),
            ("encrypt", &["--key", key, "--old-key", key]),
            ("decrypt", &["--key", key]),
            ("convert", &["--codec", "vp8"]),
            ("convert", &["--codec", "h264"]),
            (
                "hide",
                &[
                    "--area",
                    "32x16+8+8@1-2",
                    "--texts",
                    "1-2",
                    "--silence",
                    "1-2",
                    "--tags",
                ],
            ),
        ] {
            // Only the name tells to make a WebM file from a Matroska one.
            let output = folder.path(if command == "remux" { "b.webm" } else { "b.bmp" });
            let result = to_file(command, &path, &output, options);
            let is_expected = matches!(result.code, 0 | 1)
                || (matches!(command, "repair" | "thumbnails" | "convert" | "hide") && result.code == 3);
            assert!(is_expected, "{round} {command}: {result:?}");
            // The note about signatures is not an error.
            let is_error = |line: &str| line.starts_with("cadeau: ") && !line.starts_with("cadeau: note: ");
            assert_eq!(
                result.code == 1,
                result.stderr.lines().any(is_error),
                "{round} {command}: {result:?}"
            );
            let made: Vec<_> = folder.names().into_iter().filter(|name| name != "a").collect();
            assert_eq!(made.is_empty(), result.code == 1, "{round} {command}: {made:?}");
            for name in made {
                assert!(!name.ends_with(".part"));
                fs::remove_file(folder.path(name)).unwrap();
            }
        }
        assert_eq!(folder.names(), ["a"]);
    }
}
