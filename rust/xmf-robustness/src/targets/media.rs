//! What puts files and decoders together.

use std::cell::OnceCell;
use std::collections::HashSet;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs, process};

use xmf_media::{
    ChangeDetector, MaxSize, PictureChecker, Preview, PreviewMode, PreviewPicture, VideoCodec, VideoDecoder, VideoFile,
};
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

/// Makes pictures of a file at several times. An exact one is right, whatever was shown before.
pub(crate) fn preview(data: &[u8]) {
    let mut input = Input(data);
    let mut calls = Input(input.take(24));
    FILE.with(|file| {
        let path = &file.get_or_init(TemporaryFile::new).0;
        fs::write(path, input.0).expect("the folder for temporary files is writable");
        make_pictures(path, &mut calls);
    });
}

/// A picture of a file, or `None` where it cannot be decoded.
type Shown = Option<(u32, u32, u64, Vec<u8>)>;

/// Returns the pictures that can be the one of a time, or `None` if any can.
///
/// In a valid file, there is only one. When times go back, several key frames can be the last one before the time, and which one is
/// found depends on what was read before. After other damage, only the index leads to some of the key frames.
fn possible_pictures(path: &Path, time_ns: u64) -> Option<Vec<Shown>> {
    let mut file = VideoFile::open(path).expect("it was opened before");
    let track = file.track();
    let mut packets = Vec::new();
    while let Some(packet) = file.next_packet().ok()? {
        packets.push((packet.time_ns, packet.is_key_frame, packet.data.to_vec()));
    }
    // A cluster can seem to be in another one. Then the index leads to frames that reading does not find.
    for time_ns in [time_ns, u64::MAX] {
        let mut file = VideoFile::open(path).expect("it was opened before");
        file.seek(time_ns).ok()?;
        if let Some(found) = file.next_packet().ok()? {
            let is_found =
                |(time_ns, _, data): &(u64, bool, Vec<u8>)| (*time_ns, &data[..]) == (found.time_ns, found.data);
            packets.iter().find(|packet| is_found(packet))?;
        }
    }
    let keys = (0..packets.len()).filter(|index| packets[*index].1);
    let first = keys.clone().next();
    let is_possible = |index: &usize| packets[*index].0 <= time_ns || Some(*index) == first;
    let is_sorted = packets.windows(2).all(|pair| pair[0].0 <= pair[1].0);
    let mut keys: Vec<_> = keys.filter(is_possible).collect();
    let mut key_times = HashSet::new();
    if is_sorted && keys.iter().all(|index| key_times.insert(packets[*index].0)) {
        keys.drain(..keys.len().saturating_sub(1));
    }

    let decode = |start: usize| {
        let mut decoder = VideoDecoder::new(track.codec, 1);
        decoder.set_colors(track.colors);
        let last_ns = time_ns.max(packets[start].0);
        for (time_ns, _, data) in &packets[start..] {
            if decoder.picture().is_some() && *time_ns > last_ns {
                break;
            }
            if data.is_empty() {
                continue;
            }
            decoder.decode(data, *time_ns).ok()?;
            while decoder.next_picture().is_some() {}
        }
        let picture = decoder.picture()?;
        let step = 4 * picture.width as usize;
        let mut pixels = vec![0; step * picture.height as usize];
        picture.to_bgra(&mut pixels, step).ok()?;
        Some((picture.width, picture.height, picture.time_ns, pixels))
    };
    Some(keys.into_iter().map(decode).collect())
}

/// Checks an exact picture, whatever the preview showed before.
fn check_exact(path: &Path, preview: &mut Preview, time_ns: u64) {
    let is_scaled = preview.file().track().display_size.is_some();
    let max = MaxSize::default();
    let shown = preview.last_picture(max).ok().map(|picture| checked(picture, max));
    let Some(possible) = possible_pictures(path, time_ns) else {
        return;
    };
    let is_possible = possible.iter().any(|expected| match (&shown, expected) {
        (Some(shown), Some(expected)) if is_scaled => shown.2 == expected.2,
        (shown, expected) => shown == expected,
    });
    assert!(
        is_possible || (possible.is_empty() && shown.is_none()),
        "another picture at {time_ns} ns, from {} key frames",
        possible.len()
    );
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
        let _ = picture.map(|picture| checked(picture, max));
        if kind % 6 > 3 {
            check_exact(path, &mut preview, time_ns);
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
