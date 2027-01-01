//! Recordings with sound.

use std::time::Instant;

use super::*;

const NONE: u32 = 0;
const S16: u32 = 1;
const F32: u32 = 2;

const VP8: u32 = 0;
const VP9: u32 = 1;
const AV1: u32 = 2;

impl Recorder {
    fn set_audio(&self, format: u32, rate: u32, channels: u32) -> bool {
        // SAFETY: The recorder is valid, and only this thread uses it.
        unsafe { (tested_new().set_audio_format)(self.ptr, format, rate, channels) }
    }

    /// Gives samples, in the format of the recorder.
    fn update_audio(&self, samples: &[u8], frame_len: usize, time: u64) -> bool {
        let count = u32::try_from(samples.len() / frame_len).unwrap();
        // SAFETY: The recorder is valid, only this thread uses it, and the caller gives the right length.
        unsafe { (tested_new().update_audio)(self.ptr, samples.as_ptr().cast(), count, time) }
    }
}

/// Makes a sound that is heard for the first 100 ms of each second.
fn beeps(format: u32, rate: u32, channels: u32, frames: core::ops::Range<u64>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for n in frames {
        let is_loud = n % u64::from(rate) < u64::from(rate / 10);
        let wave = (n as f64 / f64::from(rate) * 700.0 * std::f64::consts::TAU).sin();
        let sample = if is_loud { 0.4 * wave } else { 0.0 };
        for _ in 0..channels {
            #[allow(clippy::cast_possible_truncation)]
            match format {
                S16 => bytes.extend(((sample * 32767.0) as i16).to_ne_bytes()),
                _ => bytes.extend((sample as f32).to_ne_bytes()),
            }
        }
    }
    bytes
}

/// A recording with both tracks. All times are in milliseconds.
#[derive(Default)]
struct SoundMovie {
    pictures: Movie,
    packet_count: usize,
    /// Start of each beep.
    beeps: Vec<i64>,
    /// End of the sound, in samples at 48 kHz.
    sound_end: i64,
    has_holes: bool,
}

impl SoundMovie {
    fn open(path: &Path) -> Self {
        Self::parse(&fs::read(path).unwrap())
    }

    /// Reads a recording, checks the order of the packets, and decodes the sound.
    fn parse(data: &[u8]) -> Self {
        let contents = Contents::read(data);
        let mut movie = Self::default();
        movie.pictures.codec = contents.codec;
        let opus = StreamHeader::parse(&contents.sound_header.unwrap()).unwrap();

        let channels = match opus.channels {
            xmf_opus::Channels::Mono => 1,
            xmf_opus::Channels::Stereo => 2,
        };
        let mut decoder = xmf_opus::Decoder::new(xmf_opus::SampleRate::Hz48000, opus.channels);
        let mut output = vec![0.0f32; 5760 * channels];
        let mut position = -i64::from(opus.pre_skip);
        let mut last_loud = i64::MIN / 2;
        let mut last_time = 0;
        for packet in contents.packets {
            // MP4 has other units.
            let time = i64::try_from((packet.time_ns + 500_000) / 1_000_000).unwrap();
            assert!(time >= last_time, "{time} after {last_time}");
            last_time = time;
            if packet.kind == Kind::Picture {
                movie.pictures.frames.push(Frame {
                    time,
                    is_key: packet.is_key,
                    data: packet.data,
                });
                continue;
            }
            if packet.kind == Kind::Event {
                continue;
            }
            movie.packet_count += 1;
            let start = time * 48 - i64::from(opus.pre_skip);
            assert!(start >= position);
            movie.has_holes |= start > position;
            position = start;
            let len = decoder.decode(&packet.data, &mut output).unwrap();
            for samples in output[..len * channels].chunks_exact(channels) {
                assert!(samples[0].is_finite());
                if samples[0].abs() > 0.05 {
                    if position - last_loud > 9600 {
                        movie.beeps.push((position + 24).div_euclid(48));
                    }
                    last_loud = position;
                }
                position += 1;
            }
            position -= packet.padding_ns * 48_000 / 1_000_000_000;
        }
        movie.sound_end = position;
        movie
    }

    #[track_caller]
    fn assert_beeps(&self, expected: &[i64]) {
        let is_near = |(a, b): (&i64, &i64)| (a - b).abs() <= 2;
        let is_same = self.beeps.len() == expected.len() && self.beeps.iter().zip(expected).all(is_near);
        assert!(is_same, "{:?} instead of {expected:?}", self.beeps);
    }
}

/// A recorder with sound, whose time is 1000.
fn sound_recorder(path: &Path, format: u32, rate: u32, channels: u32) -> Recorder {
    let recorder = recorder(tested(), path, 32, 32);
    assert!(recorder.set_audio(format, rate, channels));
    recorder
}

/// Records beeps for `duration`, in blocks of 20 ms that come at their end. The pictures are white during the beeps.
fn record(recorder: &Recorder, format: u32, rate: u32, channels: u32, duration: u64) {
    let block = u64::from(rate / 50);
    let frame_len = channels as usize * if format == S16 { 2 } else { 4 };
    for i in 0..=duration / 20 {
        let time = 1000 + 20 * i;
        recorder.set_time(time);
        if i > 0 {
            let samples = beeps(format, rate, channels, (i - 1) * block..i * block);
            assert!(recorder.update_audio(&samples, frame_len, time - 20));
        }
        if i % 50 == 0 || i % 50 == 5 {
            recorder.update(&Bgra::grey(32, 32, if i % 50 == 0 { 255 } else { 0 }));
        }
    }
}

#[test]
#[cfg_attr(
    not(all(feature = "av1", feature = "h264", feature = "opus")),
    ignore = "needs AV1, H.264 and Opus"
)]
fn sound_and_pictures_have_the_same_times() {
    let directory = TempDir::new("sound");
    let path = directory.join("a.webm");
    let buffer = Buffer::new(tested());
    for (codec, format, rate, channels, is_live) in [
        (VP8, S16, 48_000, 2, false),
        (VP9, F32, 48_000, 2, false),
        (VP8, F32, 44_100, 1, true),
        (VP9, S16, 16_000, 1, true),
        (AV1, S16, 48_000, 1, false),
        (AV1, F32, 48_000, 2, true),
        (H264, S16, 48_000, 2, false),
        (H264, F32, 48_000, 1, true),
    ] {
        let recorder = sound_recorder(&path, format, rate, channels);
        // SAFETY: The recorder is valid, and only this thread uses it.
        assert!(unsafe { (tested_new().set_codec)(recorder.ptr, codec) });
        if is_live {
            recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
        }
        record(&recorder, format, rate, channels, 2540);
        recorder.uninit();
        let movie = if is_live {
            SoundMovie::parse(&buffer.read_all())
        } else {
            SoundMovie::open(&path)
        };
        assert_eq!(
            movie.pictures.codec,
            ["V_VP8", "V_VP9", "V_AV1", "H264"][codec as usize]
        );
        movie.assert_beeps(&[0, 1000, 2000]);
        assert_eq!(movie.sound_end, 2540 * 48);
        // The last picture is there again at the end.
        let mut expected = vec![0, 100, 1000, 1100, 2000, 2100, 2540];
        let mut expected_levels = vec![255, 0, 255, 0, 255, 0, 0];
        if is_live && codec == H264 {
            // A still picture comes again every 200 ms, since it is only in the stream with the next one.
            for start in [2100, 1100, 100] {
                let index = expected.iter().position(|time| *time == start).unwrap() + 1;
                for time in [800, 600, 400, 200] {
                    if start + time < 2540 {
                        expected.insert(index, start + time);
                        expected_levels.insert(index, 0);
                    }
                }
            }
        }
        assert_eq!(movie.pictures.times(), expected);
        let levels = movie.pictures.decode_any_size();
        let levels: Vec<_> = levels.iter().map(|picture| picture.color(9, 9)[0]).collect();
        assert_levels(&levels, &expected_levels);
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn still_pictures_are_repeated_with_sound() {
    let directory = TempDir::new("still");
    let path = directory.join("a.webm");
    let recorder = sound_recorder(&path, S16, 48_000, 1);
    recorder.update(&Bgra::grey(32, 32, 100));
    for i in 0..350u64 {
        recorder.set_time(1000 + 10 * i);
        recorder.update_audio(&beeps(S16, 48_000, 1, i * 480..(i + 1) * 480), 2, 1000 + 10 * i);
    }
    // The next one has its real time.
    recorder.set_time(4710);
    recorder.update(&Bgra::grey(32, 32, 200));
    recorder.set_time(4900);
    drop(recorder);
    let movie = SoundMovie::open(&path);
    assert_eq!(movie.pictures.times(), [0, 1000, 2000, 3000, 3710, 3900]);
    assert_levels(
        &movie
            .pictures
            .decode_any_size()
            .iter()
            .map(|x| x.color(1, 1)[0])
            .collect::<Vec<_>>(),
        &[100, 100, 100, 100, 200, 200],
    );
    movie.assert_beeps(&[0, 1000, 2000, 3000]);
    assert_eq!(movie.sound_end, 3900 * 48);
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn pictures_that_come_too_fast_are_replaced_with_sound() {
    let directory = TempDir::new("fast");
    let path = directory.join("a.webm");
    let recorder = sound_recorder(&path, S16, 48_000, 1);
    for i in 0..40 {
        recorder.set_time(1000 + 16 * i);
        recorder.update(&Bgra::grey(32, 32, 100));
    }
    drop(recorder);
    // At most 10 pictures per second.
    let times = SoundMovie::open(&path).pictures.times();
    assert_eq!(times, [0, 100, 200, 300, 400, 500, 600, 624]);
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn pictures_do_not_wait_for_missing_sound() {
    let directory = TempDir::new("missing");
    let buffer = Buffer::new(tested());
    let recorder = sound_recorder(&directory.join("a.webm"), F32, 48_000, 2);
    recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
    let mut live = Vec::new();
    for i in 0..60i64 {
        recorder.set_time(1000 + 100 * u64::try_from(i).unwrap());
        // The screen is still for the second half.
        if i < 30 {
            recorder.update(&Bgra::desktop(32, 32, u32::try_from(i).unwrap()));
        } else {
            recorder.flush();
        }
        live.extend(buffer.read_all());
        let last = SoundMovie::parse(&live).pictures.frames.last().unwrap().time;
        assert!(
            100 * i - last <= if i < 30 { 1100 } else { 2000 },
            "{last} at {}",
            100 * i
        );
    }
    drop(recorder);
    live.extend(buffer.read_all());
    let movie = SoundMovie::parse(&live);
    assert!(movie.beeps.is_empty() && !movie.has_holes);
    assert_eq!(movie.sound_end, 5900 * 48);
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn long_gaps_are_fast_and_small() {
    let directory = TempDir::new("gap");
    let path = directory.join("a.webm");
    const HOUR: u64 = 3_600_000;
    let longest = if cfg!(debug_assertions) { HOUR / 12 } else { HOUR - 5000 }; // Decoding is slow in a debug build.
    for (gap, max_len, has_holes) in [
        (longest, 800_000, false),
        (8 * HOUR, 20_000, true),
        (u64::MAX / 4, 20_000, true),
    ] {
        let recorder = sound_recorder(&path, S16, 48_000, 1);
        recorder.update(&Bgra::grey(32, 32, 100));
        let samples = beeps(S16, 48_000, 1, 0..24_000);
        assert!(recorder.update_audio(&samples, 2, 1000));
        let start = Instant::now();
        recorder.set_time(1500 + gap);
        assert!(recorder.update_audio(&samples, 2, 1000 + gap));
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        drop(recorder);
        assert!(fs::metadata(&path).unwrap().len() < max_len);
        if gap < 1 << 40 {
            let movie = SoundMovie::open(&path);
            movie.assert_beeps(&[0, i64::try_from(gap).unwrap()]);
            assert_eq!(movie.has_holes, has_holes);
        }
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn wrong_sound_is_refused() {
    let directory = TempDir::new("wrong");
    let path = directory.join("a.webm");
    let recorder = recorder(tested(), &path, 32, 32);
    for (format, rate, channels) in [
        (3, 48_000, 2),
        (S16, 7_999, 1),
        (F32, 192_001, 1),
        (S16, 48_000, 0),
        (F32, 48_000, 3),
    ] {
        assert!(!recorder.set_audio(format, rate, channels));
    }
    let samples = beeps(F32, 48_000, 1, 0..48_000);
    let frame = Bgra::grey(32, 32, 100);

    // This recording has no sound.
    recorder.update(&frame);
    assert!(!recorder.update_audio(&samples, 4, 1000));
    assert!(recorder.set_audio(F32, 48_000, 1));
    assert!(!recorder.update_audio(&samples, 4, 1000));
    recorder.uninit();
    assert_eq!(Movie::open(&path).times(), [1]);

    // There is no recording.
    assert!(!recorder.update_audio(&samples, 4, 1000));
    // What is before the first picture is ignored.
    assert!(recorder.init());
    recorder.set_time(2000);
    assert!(recorder.update_audio(&samples, 4, 1000));
    recorder.update(&frame);
    assert!(recorder.update_audio(&samples[..4 * 24_000], 4, 2000));
    // It comes from the future, or is null.
    assert!(!recorder.update_audio(&samples, 4, 2001));
    assert!(!recorder.update_audio(&samples, 4, u64::MAX));
    // SAFETY: The recorder is valid, and null is allowed.
    let update_null = |count| unsafe { (tested_new().update_audio)(recorder.ptr, ptr::null(), count, 2000) };
    assert!(!update_null(0) && !update_null(480) && !update_null(u32::MAX));
    assert!(recorder.update_audio(&[], 4, 2000));
    // The setting is no longer the one of the recording, thus the length is not known.
    assert!(recorder.set_audio(S16, 48_000, 1));
    assert!(!recorder.update_audio(&samples, 4, 2000));
    assert!(recorder.set_audio(NONE, 0, 0));
    assert!(!recorder.update_audio(&samples, 4, 2000));
    recorder.uninit();
    let movie = SoundMovie::open(&path);
    movie.assert_beeps(&[0]);
    assert_eq!(movie.sound_end, 500 * 48);

    // The setting was removed.
    recorder.update(&frame);
    recorder.uninit();
    assert_eq!(Movie::open(&path).times(), [1]);
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn sound_does_not_need_to_be_aligned() {
    let directory = TempDir::new("aligned");
    let path = directory.join("a.webm");
    let recorder = sound_recorder(&path, F32, 48_000, 2);
    recorder.update(&Bgra::grey(32, 32, 100));
    let samples = [vec![0], beeps(F32, 48_000, 2, 0..9600)].concat();
    assert!(recorder.update_audio(&samples[1..], 8, 1000));
    drop(recorder);
    SoundMovie::open(&path).assert_beeps(&[0]);
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn the_clock_can_go_back_with_sound() {
    let directory = TempDir::new("back");
    let path = directory.join("a.webm");
    let recorder = sound_recorder(&path, S16, 48_000, 1);
    let second = beeps(S16, 48_000, 1, 0..48_000);
    let frame = |level| Bgra::grey(32, 32, level);
    recorder.set_time(5000);
    recorder.update(&frame(50));
    recorder.set_time(7000);
    recorder.update(&frame(100));
    assert!(recorder.update_audio(&second, 2, 6000));
    // Nothing is recorded until the clock is again where it was.
    recorder.set_time(2000);
    recorder.update(&frame(150));
    assert!(recorder.update_audio(&second, 2, 2000));
    recorder.set_time(8000);
    recorder.update(&frame(200));
    assert!(recorder.update_audio(&second, 2, 7000));
    recorder.set_time(8500);
    drop(recorder);
    let movie = SoundMovie::open(&path);
    movie.assert_beeps(&[1000, 2000]);
    assert_eq!(movie.sound_end, 3500 * 48);
    assert_eq!(movie.pictures.frames.last().unwrap().time, 3500);
}

#[test]
#[cfg_attr(
    not(all(feature = "av1", feature = "h264", feature = "opus")),
    ignore = "needs AV1, H.264 and Opus"
)]
fn the_size_can_change_with_sound() {
    let directory = TempDir::new("sizes");
    let path = directory.join("a.webm");
    for codec in [VP8, VP9, AV1, H264] {
        let recorder = sound_recorder(&path, S16, 48_000, 1);
        // SAFETY: The recorder is valid, and only this thread uses it.
        assert!(unsafe { (tested_new().set_codec)(recorder.ptr, codec) });
        // SAFETY: Same reason.
        assert!(unsafe { (tested_new().set_resize_mode)(recorder.ptr, 1) });
        // No codec can encode the third one.
        for (i, (width, height)) in (0..).zip([(32, 32), (64, 48), (70_000, 2), (16, 16)]) {
            recorder.set_time(1000 + 1000 * i);
            recorder.set_size(width, height);
            recorder.update(&Bgra::grey(width, height, 100));
            for block in 0..10 {
                recorder.set_time(1100 + 1000 * i + 100 * block);
                let start = 48_000 * i + 4800 * block;
                assert!(recorder.update_audio(
                    &beeps(S16, 48_000, 1, start..start + 4800),
                    2,
                    1000 + 1000 * i + 100 * block
                ));
            }
        }
        drop(recorder);
        let movie = SoundMovie::open(&path);
        movie.assert_beeps(&[0, 1000, 2000, 3000]);
        assert_eq!(movie.sound_end, 4000 * 48);
        let sizes: Vec<_> = movie.pictures.decode_any_size().iter().map(Picture::size).collect();
        let mut changes = sizes.clone();
        changes.dedup();
        assert_eq!(changes, [(32, 32), (64, 48), (16, 16)], "{sizes:?}");
        // Sound goes on during the size that is missing. The first picture was repeated just before the second one.
        assert_eq!(movie.pictures.key_times(), [0, 1001, 3000]);
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn recordings_without_sound_do_not_change() {
    let directory = TempDir::new("none");
    let play = |name: &str, has_setting: bool| {
        let path = directory.join(name);
        let recorder = recorder(tested(), &path, 32, 32);
        if has_setting {
            assert!(recorder.set_audio(S16, 48_000, 2) && recorder.set_audio(NONE, 0, 0));
            recorder.set(tested_new().set_audio_bit_rate, 96_000);
        }
        for i in 0..10 {
            recorder.set_time(1000 + 130 * i);
            recorder.update(&Bgra::grey(32, 32, 100));
        }
        drop(recorder);
        fs::read(path).unwrap().len()
    };
    // The encoder can choose another speed when the computer is busy, which sometimes changes the size by some bytes.
    let mut sizes = (0..10).map(|_| (play("a.webm", false), play("b.webm", true)));
    assert!(sizes.any(|(without, with)| without == with));
}

/// Any calls must give a valid recording: the checks are those of [`SoundMovie::parse`].
#[test]
#[cfg_attr(
    not(all(feature = "av1", feature = "h264", feature = "opus")),
    ignore = "needs AV1, H.264 and Opus"
)]
fn random_calls_give_valid_recordings() {
    let directory = TempDir::new("random");
    let path = directory.join("a.webm");
    for seed in 1..=if cfg!(debug_assertions) { 8 } else { 400 } {
        let mut random = Random(seed);
        let format = random.pick(S16..=F32);
        let (rate, channels) = (
            [8_000, 44_100, 48_000, 96_000][random.pick(0..=3) as usize],
            random.pick(1..=2),
        );
        let frame_len = channels as usize * if format == S16 { 2 } else { 4 };
        let recorder = sound_recorder(&path, format, rate, channels);
        recorder.set(recorder.functions.set_frame_rate, random.pick(1..=30));
        recorder.set(
            tested_new().set_audio_bit_rate,
            random.pick(0..=1) * random.pick(1..=900_000),
        );
        // SAFETY: The recorder is valid, and only this thread uses it.
        assert!(unsafe { (tested_new().set_codec)(recorder.ptr, random.pick(VP8..=H264)) });
        let has_events = random.pick(0..=1) == 1;
        recorder.set(tested_new().set_events_enabled, has_events);
        let mut event_count = 0;
        let mut time = 1_000_000u64;
        recorder.set_time(time);
        recorder.update(&Bgra::grey(32, 32, 100));
        for _ in 0..random.pick(1..=60) {
            time = match random.pick(0..=20) {
                0 => time - u64::from(random.pick(0..=3000)),
                1 => time + u64::from(random.pick(0..=20_000)),
                2 => time + 4_000_000,
                _ => time + u64::from(random.pick(0..=60)),
            };
            recorder.set_time(time);
            if random.pick(0..=2) == 0 {
                let event_time = time + 1000 - u64::from(random.pick(0..=3000));
                assert_eq!(
                    recorder.add_event("window", &event_count.to_string(), event_time),
                    has_events
                );
                event_count += 1;
            }
            match random.pick(0..=5) {
                0 => recorder.update(&Bgra::grey(32, 32, 50)),
                1 => recorder.update(&Bgra::desktop(32, 32, random.pick(0..=9))),
                2 => recorder.flush(),
                _ => {
                    // Any bytes: some numbers are not finite.
                    let len = random.pick(0..=rate / 10) as usize * frame_len;
                    let samples: Vec<u8> = (0..len).map(|_| random.pick(0..=255).to_le_bytes()[0]).collect();
                    let start = time + 500 - u64::from(random.pick(0..=1500));
                    let _ = recorder.update_audio(&samples, frame_len, start);
                }
            }
        }
        drop(recorder);
        if has_events {
            let (_, events) = events::read(&fs::read(&path).unwrap());
            let mut texts: Vec<u32> = events.iter().map(|event| event.text.parse().unwrap()).collect();
            texts.sort_unstable();
            assert_eq!(texts, (0..event_count).collect::<Vec<_>>(), "seed {seed}");
        }
        let movie = SoundMovie::open(&path);
        assert!(movie.sound_end >= 0 && !movie.pictures.frames.is_empty(), "seed {seed}");
        let last_picture = movie.pictures.frames.last().unwrap().time;
        // Both tracks have the same end, except when the last pictures are too close.
        assert!(
            (movie.sound_end / 48 - last_picture).abs() <= 1001,
            "seed {seed}: {} {last_picture}",
            movie.sound_end / 48
        );
        movie.pictures.decode_any_size();
    }
}
