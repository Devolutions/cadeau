//! Runs the program on recordings, as users do.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use xmf_media::VideoCodec;
use xmf_webm::{
    Chapter, CodecId, Dimensions, Encryption, Frame, FrameCipher, Muxer, Reader, SegmentHeader, Tag, TagTarget,
    TextCue, TextKind, Track,
};

#[allow(dead_code)] // Each program that uses it needs a part of it.
#[path = "../../xmf-media/tests/recordings/mod.rs"]
mod recordings;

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
    for (codec, name) in recordings::CODECS.into_iter().zip(["vp8", "vp9", "av1", "h264"]) {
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
    assert!(text.stdout.contains("encrypted: the frames cannot be read"), "{text:?}");
    let json = with_file("info", &path, &["--json"]);
    assert!(
        json.stdout.contains("\"height\": 480, \"encoding\": \"encrypted\"}"),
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
    with_file("events", &path, &[]).check_failure(1, "only WebM files have them");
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
    // They are planned.
    run(["encrypt"]).check_failure(2, "unknown command \"encrypt\"");
    for (args, message) in [
        (&["info"][..], "a file is needed (see \"cadeau info --help\")"),
        (&["info", "a", "b"], "one file too many: \"b\""),
        (&["info", "a", "--csv"], "unknown option \"--csv\""),
        (&["events", "a", "--csv", "--json"], "cannot be together"),
        (&["events", "a", "-o"], "option \"-o\" needs a value"),
        (&["remux", "a"], "the output is needed, with \"-o\""),
        (&["remux", "a", "b"], "one file too many"),
    ] {
        run(args).check_failure(2, message);
    }
}

#[test]
fn help_is_for_each_command() {
    for command in ["info", "events", "remux"] {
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
    let files = [
        rich(None),
        recordings::recording(VideoCodec::Vp8),
        recordings::recording(VideoCodec::H264),
    ];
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
        for (command, option) in [("info", "--json"), ("info", ""), ("events", "--csv")] {
            let options: &[&str] = if option.is_empty() { &[] } else { &[option] };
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
        let output = folder.path("b");
        let result = to_file("remux", &path, &output, &[]);
        assert!(matches!(result.code, 0 | 1), "{round}: {result:?}");
        assert_eq!(output.exists(), result.code == 0);
        let _ = fs::remove_file(&output);
        assert_eq!(folder.names(), ["a"]);
    }
}
