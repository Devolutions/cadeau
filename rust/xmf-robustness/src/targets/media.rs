//! What puts files and decoders together.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs, process};

use xmf_media::{ChangeDetector, MaxSize, PictureChecker, Preview, PreviewMode, PreviewPicture, VideoCodec, VideoFile};
use xmf_webm::{shorten, ProblemKind, Reader, Recovery};

use crate::input::Input;

/// File of a thread, which is deleted at its end.
pub(super) struct TemporaryFile(pub(super) PathBuf);

impl TemporaryFile {
    pub(super) fn new() -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        Self(env::temp_dir().join(format!("xmf-robustness-{}-{number}.bin", process::id())))
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

thread_local! {
    static FILE: OnceCell<TemporaryFile> = const { OnceCell::new() };
}

/// Size, time and pixels of a picture that is in its limits.
fn checked(picture: PreviewPicture<'_>, max: MaxSize) -> (u32, u32, u64, Vec<u8>) {
    assert!(picture.width > 0 && picture.height > 0);
    assert!(max.width.map_or(true, |width| picture.width <= width));
    assert!(max.height.map_or(true, |height| picture.height <= height));
    assert!(picture.step >= 4 * picture.width);
    let len = (picture.height - 1) as usize * picture.step as usize + 4 * picture.width as usize;
    let pixels = picture.data[..len].to_vec();
    (picture.width, picture.height, picture.time_ns, pixels)
}

/// Makes pictures of a file at several times. An exact one does not depend on those before.
pub(crate) fn preview(data: &[u8]) {
    let mut input = Input(data);
    let mut calls = Input(input.take(24));
    FILE.with(|file| {
        let path = &file.get_or_init(TemporaryFile::new).0;
        fs::write(path, input.0).expect("the folder for temporary files is writable");
        make_pictures(path, &mut calls);
    });
}

/// Tells whether a preview can depend on those before, although both are pictures of the file.
///
/// After damage, only the index leads to the next pictures, and the reader forgets it when a part of it is wrong. A preview does
/// not see which key frame it is at when two have the same time.
fn can_depend_on_others(path: &Path) -> bool {
    let mut file = VideoFile::open(path).expect("it was opened before");
    let mut times = HashSet::new();
    loop {
        match file.next_packet() {
            Ok(Some(packet)) if packet.is_key_frame && !times.insert(packet.time_ns) => return true,
            Ok(Some(_)) => {}
            Ok(None) => return false,
            Err(_) => return true,
        }
    }
}

fn make_pictures(path: &Path, calls: &mut Input<'_>) {
    let Ok(mut preview) = Preview::open(path) else { return };
    let end_ns = preview.end_ns().unwrap_or(0).min(1 << 40);
    for _ in 0..6 {
        let kind = calls.byte();
        let limit = |byte: u8| (byte < 100).then(|| u32::from(byte) * 3 + 1);
        let max = MaxSize {
            width: limit(calls.byte()),
            height: limit(calls.byte()),
        };
        let time_ns = match calls.byte() {
            255 => u64::MAX,
            part => end_ns / 200 * u64::from(part),
        };
        let picture = match kind % 6 {
            0 => preview.first_picture(max),
            1 => preview.next_picture(time_ns, max),
            2 => preview.last_picture(max),
            3 => preview.picture(time_ns, PreviewMode::KeyFrame, max),
            _ => preview.picture(time_ns, PreviewMode::Exact, max),
        };
        let picture = picture.ok().map(|picture| checked(picture, max));
        if kind % 6 > 3 {
            let mut other = Preview::open(path).expect("it was opened before");
            let expected = other.picture(time_ns, PreviewMode::Exact, max);
            let expected = expected.ok().map(|picture| checked(picture, max));
            assert!(
                picture == expected || can_depend_on_others(path),
                "another picture at {time_ns} ns"
            );
        }
    }
}

fn count_frames(reader: &mut Reader<impl Read + Seek>) -> usize {
    let _ = reader.seek(0);
    let mut count = 0;
    while let Ok(Some(_)) = reader.next_frame() {
        count += 1;
    }
    count
}

/// Leaves out the damaged pictures of a file, or its still parts.
pub(crate) fn pictures(data: &[u8]) {
    let mut input = Input(data);
    let (kind, max_pause_ns) = (input.byte(), input.time_ns());
    let file = Cursor::new(input.0);
    let output = Cursor::new(Vec::new());
    if kind % 2 == 0 {
        let Ok(mut recovery) = Recovery::new(file) else { return };
        let mut checker = PictureChecker::new();
        let result = recovery.repair_without_invalid_pictures(output, |track, packet| checker.is_right(track, &packet));
        let Ok((output, _)) = result else { return };
        let mut checker = PictureChecker::new();
        let mut copy = Recovery::new(output).expect("the copy is valid");
        let problems = copy.check_pictures(|track, packet| checker.is_right(track, &packet));
        for problem in problems.expect("the copy is valid") {
            assert!(problem.kind != ProblemKind::InvalidPicture, "the copy has {problem:?}");
        }
        return;
    }

    let Ok(mut reader) = Reader::new(file) else { return };
    let mut detector = None;
    let result = shorten(&mut reader, output, max_pause_ns, |track, packet| {
        let Some(codec) = VideoCodec::from_webm(&track.codec_id) else {
            return packet.frame.data.first().map_or(true, |byte| byte % 4 == 0);
        };
        let detector = detector.get_or_insert_with(|| ChangeDetector::new(codec));
        detector.is_changed(packet.frame.data)
    });
    let Ok((output, parts)) = result else { return };
    let mut end_ns = 0;
    for part in &parts {
        assert!(end_ns <= part.start_ns && part.start_ns < part.end_ns, "{parts:?}");
        end_ns = part.end_ns;
    }
    let mut copy = Reader::new(output).expect("the copy is valid");
    assert!(count_frames(&mut copy) <= input.0.len());
}
