//! Makes recordings with the recorder, from pictures and sounds that are calculated.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cadeau::xmf::encryption::EncryptionKey;
use cadeau::xmf::recorder::{
    AudioSamples, Recorder, RecorderAudio, RecorderAudioFormat, RecorderChroma, RecorderCodec, RecorderResizeMode,
};
use cadeau::xmf::signature::SigningKey;

use crate::protect::{KEYS, SIGNING_KEY};
use crate::script::{Script, EVENTS, LONG_SCRIPTS, SCRIPTS, TAGS};
use crate::Failure;

/// Clock of the recorder when a recording starts, in milliseconds.
const START: u64 = 1_000_000;

/// Time between two calls, in milliseconds.
const STEP: u64 = 20;

const CODECS: [(&str, RecorderCodec, RecorderChroma); 5] = [
    ("vp8", RecorderCodec::Vp8, RecorderChroma::I420),
    ("vp9", RecorderCodec::Vp9, RecorderChroma::I420),
    ("vp9-444", RecorderCodec::Vp9, RecorderChroma::I444),
    ("av1", RecorderCodec::Av1, RecorderChroma::I420),
    ("h264", RecorderCodec::H264, RecorderChroma::I420),
];

/// Returns a picture in BGRA: lines of marks that look like text, and a square that moves.
fn picture((width, height): (u32, u32), number: u64) -> Vec<u8> {
    let number = u32::try_from(number % 1000).unwrap_or(0);
    let square = (number * 7 % width, number * 3 % height);
    let mut data = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let is_mark = y % 12 < 7 && x.wrapping_mul(2_654_435_761).wrapping_add(y / 12 * 977) % 5 < 2;
            let is_square = (square.0..square.0 + 24).contains(&x) && (square.1..square.1 + 24).contains(&y);
            data.extend(match (is_square, is_mark) {
                (true, _) => [200, 80, 20, 255],
                (false, true) => [40, 40, 40, 255],
                (false, false) => [210, 150, (x + y).to_le_bytes()[0], 255],
            });
        }
    }
    data
}

/// Returns a sound that goes up and down, from one frame to another.
fn sound(rate: u32, channels: u32, frames: std::ops::Range<u64>) -> Vec<f32> {
    let mut samples = Vec::new();
    for frame in frames {
        #[allow(clippy::cast_precision_loss)] // They are small.
        let time = frame as f64 / f64::from(rate);
        let phase = 440.0 * time + 60.0 * (time * 2.0).sin();
        for channel in 0..channels {
            let wave = (phase * f64::from(channel + 1) * std::f64::consts::TAU).sin();
            #[allow(clippy::cast_possible_truncation)]
            samples.push((wave * 0.3) as f32);
        }
    }
    samples
}

fn record(path: &Path, script: &Script, codec: RecorderCodec, chroma: RecorderChroma) -> Result<(), Failure> {
    let to_usize = |(width, height): (u32, u32)| (width as usize, height as usize);
    let mut size = script.size;
    let (width, height) = to_usize(size);
    let mut builder = Recorder::builder(width, height)
        .codec(codec)
        .chroma(chroma)
        .resize_mode(RecorderResizeMode::Follow)
        .cues_first(script.cues_first)
        .events(script.has_events)
        .current_time(START);
    if let Some((is_float, sample_rate, channels)) = script.audio {
        let format = if is_float {
            RecorderAudioFormat::F32
        } else {
            RecorderAudioFormat::S16
        };
        builder = builder.audio(RecorderAudio {
            format,
            sample_rate,
            channels,
        });
    }
    if script.key_frame_interval > 0 {
        builder = builder.key_frame_interval(Duration::from_secs(script.key_frame_interval));
    }
    if script.is_encrypted {
        let (id, key) = KEYS[0];
        builder = builder.encryption(EncryptionKey::new(key, id));
    }
    if script.is_signed {
        builder = builder.signing_key(SigningKey::new(SIGNING_KEY));
    }
    if script.has_tags {
        for (name, value) in TAGS {
            builder = builder.tag(name, value);
        }
    }
    let mut recorder = builder.init(path)?;
    let mut events = EVENTS.iter().filter(|_| script.has_events).peekable();
    for time in (0..=script.end).filter(|time| time % STEP == 0) {
        recorder.set_current_time(START + time);
        if let Some(second) = script.second_size.filter(|_| time == script.end / 2) {
            size = second;
            let (width, height) = to_usize(size);
            recorder.set_frame_size(width, height)?;
        }
        let (interval, last) = script.pictures;
        if time % interval == 0 && time < last {
            let (width, height) = to_usize(size);
            recorder.update_frame(&picture(size, time / interval), 0, 0, width, height, width * 4)?;
        }
        while let Some((time, kind, text)) = events.next_if(|(start, ..)| *start <= time) {
            recorder.add_event(kind, text, START + time)?;
        }
        if let Some((is_float, rate, channels)) = script.audio {
            let start = time.saturating_sub(STEP);
            if start < time && script.sound.iter().any(|(first, end)| (*first..*end).contains(&start)) {
                let frame = |time: u64| time * u64::from(rate) / 1000;
                let samples = sound(rate, channels, frame(start)..frame(time));
                if is_float {
                    recorder.update_audio(AudioSamples::F32(&samples), START + start)?;
                } else {
                    #[allow(clippy::cast_possible_truncation)]
                    let samples: Vec<i16> = samples.iter().map(|sample| (sample * 32767.0) as i16).collect();
                    recorder.update_audio(AudioSamples::S16(&samples), START + start)?;
                }
            }
        }
        if recorder.get_timeout() == 0 {
            recorder.timeout();
        }
    }
    recorder.finish()?;
    Ok(())
}

/// Makes all the recordings in a folder. Those that are already there are not made again.
///
/// # Errors
///
/// Fails when the recorder does.
pub fn record_all(folder: &Path) -> Result<Vec<PathBuf>, Failure> {
    record_scripts(folder, &SCRIPTS, "")
}

/// Makes the recordings of an hour whose names contain `filter`.
///
/// # Errors
///
/// Fails when the recorder does.
pub fn record_long(folder: &Path, filter: &str) -> Result<Vec<PathBuf>, Failure> {
    record_scripts(folder, &LONG_SCRIPTS, filter)
}

fn record_scripts(folder: &Path, scripts: &[Script], filter: &str) -> Result<Vec<PathBuf>, Failure> {
    let mut paths = Vec::new();
    for (codec_name, codec, chroma) in CODECS {
        let is_mp4 = codec == RecorderCodec::H264;
        // MP4 files cannot be protected.
        for script in scripts
            .iter()
            .filter(|script| !is_mp4 || !(script.is_encrypted || script.is_signed))
        {
            let extension = if is_mp4 { "mp4" } else { "webm" };
            let path = folder.join(format!("{codec_name}-{}.{extension}", script.name));
            let is_chosen = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains(filter));
            if !is_chosen {
                continue;
            }
            if !path.exists() {
                record(&path, script, codec, chroma).map_err(|error| format!("{}: {error}", path.display()))?;
            }
            paths.push(path);
        }
    }
    Ok(paths)
}
