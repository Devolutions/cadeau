//! What reads MP4 files.

use std::io::Cursor;

use xmf_mp4::{Codec, Recording, Track};

use crate::input::Input;

/// Reads, seeks, and copies.
pub(crate) fn mp4(data: &[u8]) {
    let mut input = Input(data);
    let count = usize::from(input.byte() % 24);
    let mut calls = Input(input.take(3 * count));
    let file = input.0;
    let Ok(recording) = Recording::parse(Cursor::new(file)) else {
        return;
    };
    let frame_count = recording.frame_count() as usize;
    assert!(frame_count <= file.len(), "more frames than bytes");
    let _ = (
        recording.codec(),
        recording.dimensions(),
        recording.colour(),
        recording.duration_ns(),
        recording.audio(),
        recording.has_events(),
    );
    let recording_codec = recording.codec();
    let tags = recording.tags().iter();
    let tags_len: usize = tags.map(|(name, value)| name.len() + value.len()).sum();
    // The longest names that are not in the file are those of the older form.
    assert!(tags_len <= file.len() + 12, "the tags are longer than the file");
    let mut frames = recording.into_frames();
    // Lengths can become start codes, and the parameter sets are added to key frames.
    // For AV1, the sample entry can be added to each frame.
    let is_av1 = recording_codec == Codec::Av1;
    let max_len = file.len() * if is_av1 { 64.max(frame_count) } else { 64 };
    let read = |frames: &mut xmf_mp4::Frames<_>, max_count: usize| {
        let (mut total, mut steps, mut pictures) = (0, 0, 0);
        while steps < max_count {
            match frames.next_frame() {
                Ok(Some(frame)) => {
                    total += frame.data.len();
                    pictures += usize::from(frame.track == Track::Video);
                }
                Ok(None) => break,
                // An error is only for one frame.
                Err(_) => {}
            }
            steps += 1;
            assert!(pictures <= frame_count, "more frames than the file has");
            assert!(steps <= 2 * file.len(), "more frames than bytes");
        }
        assert!(total <= max_len, "{total} bytes from {}", file.len());
    };
    for _ in 0..count {
        let kind = calls.byte();
        if kind % 2 == 0 {
            frames.set_track_enabled(Track::Audio, kind & 2 == 0);
            frames.set_track_enabled(Track::Events, kind & 4 == 0);
            read(&mut frames, calls.u16().into());
        } else {
            let time = u64::from(calls.u16()) << (kind >> 2);
            let found = frames.seek(time);
            assert_eq!(frames.seek(time), found, "the same time again");
        }
    }
    frames.seek(0);
    read(&mut frames, usize::MAX);

    let recording = Recording::parse(Cursor::new(file)).expect("it was parsed before");
    let Ok(output) = recording.remux(Vec::new()) else {
        return;
    };
    // Each frame can be one byte long, and have its own chunk.
    assert!(
        output.len() <= 1024 + 32 * file.len(),
        "{} bytes from {}",
        output.len(),
        file.len()
    );
    let copy = Recording::parse(Cursor::new(&output)).expect("the copy is valid");
    assert!(copy.frame_count() as usize <= frame_count);
    copy.remux(Vec::new()).expect("the copy is valid");
}
