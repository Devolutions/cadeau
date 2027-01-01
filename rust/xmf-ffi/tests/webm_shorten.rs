//! Copies recordings without their still parts, as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::multiple_unsafe_ops_per_block)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::ptr;
use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::path::PathBuf;
use std::{env, process};

use xmf_ffi::*;
use xmf_webm::Reader;

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;

const QUIET_SOUND: u32 = 1;

const MS: u64 = 1_000_000;
const WIDTH: u32 = 160;
const HEIGHT: u32 = 96;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-shorten-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }

    /// Track, time in milliseconds, and data.
    fn read(&self, name: &str) -> Vec<(u8, u64, Vec<u8>)> {
        let mut reader = Reader::new(File::open(self.0.join(name)).unwrap()).unwrap();
        let mut frames = Vec::new();
        while let Some(packet) = reader.next_frame().unwrap() {
            let frame = packet.frame;
            frames.push((frame.track.get(), frame.timestamp_ns / MS, frame.data.to_vec()));
        }
        frames
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What to record for 20 seconds, with 10 steps per second.
struct Source {
    codec: u32,
    /// Changes the pixels at a step.
    draw: fn(u64, &mut [u8]),
    /// Amplitude of a tone at a step, or `None` to record without sound.
    sound: Option<fn(u64) -> f64>,
    /// Step of an event.
    event: Option<u64>,
}

impl Source {
    fn record(&self, path: &CStr) {
        unsafe {
            let recorder = XmfRecorder_New();
            XmfRecorder_SetFrameSize(recorder, WIDTH, HEIGHT);
            XmfRecorder_SetFrameRate(recorder, 10);
            assert!(XmfRecorder_SetCodec(recorder, self.codec));
            XmfRecorder_SetCurrentTime(recorder, 0);
            if self.sound.is_some() {
                assert!(XmfRecorder_SetAudioFormat(recorder, 1, 48_000, 1));
            }
            XmfRecorder_SetEventsEnabled(recorder, self.event.is_some());
            XmfRecorder_SetFileName(recorder, path.as_ptr());
            assert!(XmfRecorder_Init(recorder));
            let mut pixels = vec![200; (WIDTH * HEIGHT * 4) as usize];
            let mut given = Vec::new();
            for step in 0..200 {
                let time = step * 100;
                XmfRecorder_SetCurrentTime(recorder, time);
                (self.draw)(step, &mut pixels);
                // Without sound, the time of a picture is only right when they are given all the time.
                if self.sound.is_none() || pixels != given {
                    given.clone_from(&pixels);
                    XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, WIDTH, HEIGHT, WIDTH * 4);
                }
                if let Some(sound) = self.sound {
                    let amplitude = sound(step) * 32_768.0;
                    let sample = |index: u64| (((step * 4800 + index) as f64 * 0.06).sin() * amplitude) as i16;
                    let samples: Vec<i16> = (0..4800).map(sample).collect();
                    XmfRecorder_UpdateAudio(recorder, samples.as_ptr().cast(), 4800, time);
                }
                if self.event == Some(step) {
                    let (kind, text) = (c"key", c"a");
                    assert!(XmfRecorder_AddEvent(recorder, kind.as_ptr(), text.as_ptr(), time));
                }
                if XmfRecorder_GetTimeout(recorder) == 0 {
                    XmfRecorder_Timeout(recorder);
                }
            }
            XmfRecorder_Uninit(recorder);
            XmfRecorder_Free(recorder);
        }
    }
}

/// Draws only a shape of the size of a letter, at a place that depends on `position`.
fn draw_shape(position: u64, pixels: &mut [u8]) {
    pixels.fill(200);
    let (x0, y0) = (8 + position as usize % 140, 40);
    for y in y0..y0 + 12 {
        for x in x0..x0 + 8 {
            if (x + y) % 2 == 0 {
                let start = (y * WIDTH as usize + x) * 4;
                pixels[start..start + 3].fill(120);
            }
        }
    }
}

/// Returns the parts that were removed, in milliseconds.
fn shorten(input: &CStr, output: &CStr, flags: u32) -> Vec<(u64, u64)> {
    let mut parts = [XmfWebMPart { start: 0, end: 0 }; 30];
    let count = unsafe {
        XmfWebM_ShortenFile(
            input.as_ptr(),
            output.as_ptr(),
            1000 * MS,
            flags,
            parts.as_mut_ptr(),
            30,
        )
    };
    let parts = &parts[..usize::try_from(count).unwrap()];
    parts.iter().map(|part| (part.start / MS, part.end / MS)).collect()
}

fn total(parts: &[(u64, u64)]) -> u64 {
    parts.iter().map(|(start, end)| end - start).sum()
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "opus")), ignore = "needs AV1 and Opus")]
fn small_changes_stay() {
    let dir = TempDir::new("changes");
    let (input, output) = (dir.path("input.webm"), dir.path("é.webm"));
    for codec in 0..3 {
        for sound in [None, Some((|_| 0.0) as fn(u64) -> f64)] {
            let has_sound = sound.is_some();
            // The shape moves for 3 s, once at 10 s, and at the end.
            let source = Source {
                codec,
                draw: |step, pixels| {
                    if step < 30 || step == 100 || step == 199 {
                        draw_shape(step * 9, pixels);
                    }
                },
                sound,
                event: None,
            };
            source.record(&input);
            let parts = shorten(&input, &output, 0);
            let what = format!("codec {codec}, sound {has_sound}: {parts:?}");
            assert!((12_000..=16_000).contains(&total(&parts)), "{what}");

            // The change is not in a part that was removed, and its picture is there.
            let is_removed = |time: u64| parts.iter().any(|(start, end)| (*start..*end).contains(&time));
            assert!(!(0..=2900).any(is_removed) && !is_removed(10_000), "{what}");
            let pictures = |name| -> Vec<_> { dir.read(name).into_iter().filter(|frame| frame.0 == 1).collect() };
            let before = pictures("input.webm");
            // The largest one is the change.
            let change = before.iter().filter(|frame| (9900..=10_200).contains(&frame.1));
            let change = change.max_by_key(|frame| frame.2.len()).unwrap();
            let removed: u64 = parts
                .iter()
                .filter(|part| part.0 < change.1)
                .map(|part| part.1 - part.0)
                .sum();
            let moved = (1, change.1 - removed, change.2.clone());
            assert!(pictures("é.webm").contains(&moved), "{what}");

            if has_sound {
                let frames = dir.read("é.webm");
                let times: Vec<_> = frames
                    .iter()
                    .filter(|frame| frame.0 == 2)
                    .map(|frame| frame.1)
                    .collect();
                assert!(times.windows(2).all(|times| times[1] - times[0] == 20), "{what}");
            }
        }
    }
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn colors_and_fades_are_changes() {
    let dir = TempDir::new("fades");
    let (input, output) = (dir.path("input.webm"), dir.path("output.webm"));
    for codec in 0..3 {
        // From 5 s to 15 s, the picture gets darker by 100 levels.
        let source = Source {
            codec,
            draw: |step, pixels| {
                pixels.fill(200 - step.clamp(50, 150) as u8 + 50);
            },
            sound: None,
            event: None,
        };
        source.record(&input);
        let parts = shorten(&input, &output, 0);
        let in_fade = |(start, end): &(u64, u64)| end.min(&15_000).saturating_sub(*start.max(&5000));
        let removed: u64 = parts.iter().map(in_fade).sum();
        assert!(removed <= 1000, "codec {codec}: {parts:?}");
        assert!(total(&parts) >= 3900, "codec {codec}: {parts:?}");

        // Another color with the same brightness.
        let source = Source {
            draw: |step, pixels| {
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.copy_from_slice(if (100..199).contains(&step) {
                        &[200, 120, 100, 255]
                    } else {
                        &[120, 120, 120, 255]
                    });
                }
            },
            ..source
        };
        source.record(&input);
        let parts = shorten(&input, &output, 0);
        assert_eq!(parts.len(), 2, "codec {codec}: {parts:?}");
        assert!(parts[0].1 <= 10_000 && parts[1].0 >= 10_000, "codec {codec}: {parts:?}");
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn sounds_and_events_are_not_removed() {
    let dir = TempDir::new("sounds");
    let (input, output) = (dir.path("input.webm"), dir.path("output.webm"));
    // A quiet sound of -66 dBFS all the time, and a loud one from 5 s to 7 s.
    let mut source = Source {
        codec: 0,
        draw: |_, _| {},
        sound: Some(|step| if (50..70).contains(&step) { 0.2 } else { 0.0005 }),
        event: Some(150),
    };
    source.record(&input);
    assert_eq!(shorten(&input, &output, 0), []);
    let parts = shorten(&input, &output, QUIET_SOUND);
    assert_eq!(parts.len(), 3, "{parts:?}");
    let is_removed = |time: u64| parts.iter().any(|(start, end)| (*start..*end).contains(&time));
    assert!(!(5000..=7000).any(is_removed) && !is_removed(15_000), "{parts:?}");
    assert!(total(&parts) > 13_000, "{parts:?}");

    // Silence after a sound counts, although the decoder does not always return to 0.
    source.sound = Some(|step| if (50..70).contains(&step) { 0.001 } else { 0.0 });
    source.record(&input);
    let parts = shorten(&input, &output, 0);
    assert_eq!(parts.len(), 3, "{parts:?}");
    assert!(total(&parts) > 13_000, "{parts:?}");
}

#[test]
fn errors_are_negative() {
    let dir = TempDir::new("errors");
    let (input, output) = (dir.path("input.webm"), dir.path("output.webm"));
    let missing = dir.path("missing.webm");
    fs::write(dir.0.join("noise.webm"), [7; 5000]).unwrap();
    let noise = dir.path("noise.webm");
    let source = Source {
        codec: 0,
        draw: |step, pixels| {
            draw_shape(step / 100, pixels);
        },
        sound: None,
        event: None,
    };
    source.record(&input);
    let mut parts = [XmfWebMPart { start: 0, end: 0 }; 2];
    unsafe {
        let none = ptr::null_mut();
        let call = |input: &CStr, output: &CStr, max_pause, flags, capacity| {
            XmfWebM_ShortenFile(input.as_ptr(), output.as_ptr(), max_pause, flags, none, capacity)
        };
        assert_eq!(call(&missing, &output, 1, 0, 0), ERROR_OPEN);
        assert_eq!(call(&noise, &output, 1, 0, 0), ERROR_INVALID_FILE);
        assert_eq!(call(&input, &output, 0, 0, 0), ERROR_ARGUMENT);
        assert_eq!(call(&input, &output, 1, 2, 0), ERROR_ARGUMENT);
        assert_eq!(call(&input, &output, 1, 0, 1), ERROR_ARGUMENT);
        assert_eq!(
            XmfWebM_ShortenFile(ptr::null(), output.as_ptr(), 1, 0, none, 0),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfWebM_ShortenFile(input.as_ptr(), ptr::null(), 1, 0, none, 0),
            ERROR_ARGUMENT
        );
        // The number of parts can be more than there is room for.
        assert_eq!(call(&input, &output, 1000 * MS, 0, 0), 2);
        let result = XmfWebM_ShortenFile(input.as_ptr(), output.as_ptr(), 1000 * MS, 0, parts.as_mut_ptr(), 1);
        assert_eq!(result, 2);
    }
    assert!(parts[0].end > parts[0].start);
    assert_eq!(parts[1], XmfWebMPart { start: 0, end: 0 });
}
