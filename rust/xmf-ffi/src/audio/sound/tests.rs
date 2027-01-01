#![allow(clippy::unwrap_used, clippy::cast_possible_wrap)]

use std::f64::consts::PI;

use xmf_opus::Decoder;

use super::super::SampleFormat;
use super::*;

fn encoder(rate: u32, channels: u32) -> SoundEncoder {
    let config = AudioConfig {
        format: AudioFormat::new(SampleFormat::S16, rate, channels).unwrap(),
        bit_rate: 0,
        has_constant_size: false,
    };
    SoundEncoder::new(config).unwrap()
}

/// Makes a sound that is heard for 100 ms at the start of each second, on the left channel only.
fn beeps(rate: u32, channels: usize, frames: core::ops::Range<u64>) -> Vec<u8> {
    let rate = u64::from(rate);
    let mut bytes = Vec::new();
    for n in frames {
        let t = n as f64 / rate as f64;
        let level = if n % rate < rate / 10 { 12000.0 } else { 0.0 };
        #[allow(clippy::cast_possible_truncation)]
        let sample = (level * (2.0 * PI * 700.0 * t).sin()) as i16;
        for channel in 0..channels {
            bytes.extend((if channel == 0 { sample } else { 0 }).to_ne_bytes());
        }
    }
    bytes
}

/// What a player hears.
struct Player {
    decoder: Decoder,
    channels: usize,
    /// Position of the next sample, without the delay of the encoder.
    position: i64,
    is_loud: bool,
    /// Start of each beep, in samples.
    onsets: Vec<i64>,
    /// Packets that are missing before a position.
    holes: Vec<(i64, i64)>,
    packet_count: usize,
    /// How many samples of the first channel are kept.
    kept_len: usize,
    samples: Vec<f32>,
}

impl Player {
    fn new(encoder: &SoundEncoder, kept_len: usize) -> Self {
        let header = encoder.header();
        Self {
            decoder: Decoder::new(SampleRate::Hz48000, header.channels),
            channels: encoder.channel_count(),
            position: -i64::from(header.pre_skip),
            is_loud: false,
            onsets: Vec::new(),
            holes: Vec::new(),
            packet_count: 0,
            kept_len,
            samples: Vec::new(),
        }
    }

    /// Plays the packets that are ready.
    fn play(&mut self, encoder: &mut SoundEncoder) {
        let mut output = vec![0.0f32; 5760 * self.channels];
        while let Some(packet) = encoder.pop_packet() {
            self.packet_count += 1;
            let start = i64::try_from(packet.timestamp_ns / 1_000_000 * 48).unwrap() - 312;
            assert!(start >= self.position);
            if start > self.position {
                self.holes.push((self.position, start - self.position));
                self.position = start;
            }
            let len = self.decoder.decode(&packet.data, &mut output).unwrap();
            let padding = packet.discard_padding_ns.unwrap_or(0) * 48_000 / 1_000_000_000;
            for frame in output[..len * self.channels].chunks_exact(self.channels) {
                if self.position >= 0 && self.samples.len() < self.kept_len {
                    self.samples.push(frame[0]);
                }
                let is_loud = frame[0].abs() > 0.05;
                // The end of a beep is where the sound stays low.
                if is_loud && !self.is_loud && self.onsets.last().map_or(true, |last| self.position - last > 9600) {
                    self.onsets.push(self.position);
                }
                self.is_loud = is_loud;
                self.position += 1;
            }
            self.position -= padding;
        }
    }
}

/// Encodes and plays blocks of beeps. Each one is a time in milliseconds, and a range of samples.
fn play(rate: u32, channels: u32, blocks: &[(i64, core::ops::Range<u64>)], end: i64) -> Player {
    let mut encoder = encoder(rate, channels);
    let mut player = Player::new(&encoder, 0);
    for (time, frames) in blocks {
        let samples = beeps(rate, channels as usize, frames.clone());
        encoder.push(&samples, *time, |encoder| player.play(encoder));
    }
    encoder.finish(end);
    player.play(&mut encoder);
    player
}

#[track_caller]
fn assert_onsets(player: &Player, expected_ms: &[i64]) {
    let near = |(onset, expected): (&i64, &i64)| (onset - expected * 48).abs() < 100; // 2 ms
    let is_same = player.onsets.len() == expected_ms.len() && player.onsets.iter().zip(expected_ms).all(near);
    assert!(
        is_same,
        "{:?} {expected_ms:?}",
        player.onsets.iter().map(|x| x / 48).collect::<Vec<_>>()
    );
}

#[test]
fn all_formats_keep_their_times_and_length() {
    for (rate, channels) in [(8_000, 1), (44_100, 2), (48_000, 1), (48_000, 2), (192_000, 2)] {
        // 2.35 seconds in blocks of 50 ms.
        let block = u64::from(rate / 20);
        let blocks: Vec<_> = (0..47).map(|i| (50 * i as i64, i * block..(i + 1) * block)).collect();
        let player = play(rate, channels, &blocks, 0);
        assert_onsets(&player, &[0, 1000, 2000]);
        assert_eq!(player.position, 2350 * 48, "{rate} Hz");
        assert!(player.holes.is_empty());
    }
}

#[test]
fn sound_can_start_late_or_early() {
    assert_onsets(&play(48_000, 1, &[(730, 0..60_000)], 0), &[730, 1730]);
    // What is before the start is cut: 0.6 seconds, with the first beep.
    let player = play(44_100, 1, &[(-600, 0..88_200)], 0);
    assert_onsets(&player, &[400]);
    assert_eq!(player.position, 1400 * 48);
    // Nothing is left.
    assert_eq!(
        play(48_000, 1, &[(-1000, 0..48_000), (i64::MIN, 0..48_000)], 0).position,
        0
    );
}

#[test]
fn gaps_become_silence() {
    let second = 0..48_000;
    // 300 ms are encoded. The longer ones use packets that are always the same.
    let longest = if cfg!(debug_assertions) { 300_000 } else { 3_600_000 }; // Decoding is slow in a debug build.
    for gap in [300, 7_770, longest] {
        let player = play(48_000, 1, &[(0, second.clone()), (1000 + gap, second.clone())], 0);
        assert_onsets(&player, &[0, 1000 + gap]);
        assert_eq!(player.position, (2000 + gap) * 48);
        assert!(player.holes.is_empty());
    }
    // The packets of a longer one are missing.
    for gap in [3_600_100, 1_000_000_000_000] {
        let player = play(48_000, 1, &[(0, second.clone()), (1000 + gap, second.clone())], 0);
        assert_onsets(&player, &[0, 1000 + gap]);
        assert_eq!(player.holes.len(), 1);
        assert!(player.packet_count < 200);
    }
}

#[test]
fn overlaps_are_dropped() {
    let second = 0..48_000;
    // The clock goes back by 400 ms, then by an hour.
    let blocks = [
        (0, second.clone()),
        (600, second.clone()),
        (-3_600_000, second.clone()),
        (1600, second),
    ];
    let player = play(48_000, 1, &blocks, 0);
    assert_onsets(&player, &[0, 1600]);
    assert_eq!(player.position, 2600 * 48);
}

#[test]
fn times_can_be_irregular() {
    // Each time is up to 30 ms late.
    let blocks: Vec<_> = (0..500u64)
        .map(|i| (10 * i as i64 + (i * 7919 % 31) as i64, i * 480..(i + 1) * 480))
        .collect();
    let player = play(48_000, 1, &blocks, 0);
    let expected: Vec<_> = (0..5).map(|i| 1000 * i).collect();
    let is_near = |(onset, expected): (&i64, &i64)| (0..=30).contains(&(onset / 48 - expected));
    assert_eq!(player.onsets.len(), expected.len());
    assert!(player.onsets.iter().zip(&expected).all(is_near), "{:?}", player.onsets);
    // Nothing is cut or added: the beeps are still one second apart, except for the change of speed.
    let distances: Vec<_> = player
        .onsets
        .windows(2)
        .map(|pair| pair[1] - pair[0] - 48_000)
        .collect();
    assert!(distances.iter().all(|distance| distance.abs() < 48), "{distances:?}");
}

#[test]
fn sound_can_be_replaced_with_silence() {
    let mut encoder = encoder(48_000, 1);
    let mut player = Player::new(&encoder, 0);
    encoder.push(&beeps(48_000, 1, 0..24_000), 0, |_| {});
    encoder.fill_until(510); // Too short.
    assert_eq!(encoder.end_ms(), 500);
    encoder.fill_until(2500);
    assert_eq!(encoder.end_ms(), 2500);
    // The first half of this is too late.
    encoder.push(&beeps(48_000, 1, 0..96_000), 1500, |_| {});
    encoder.finish(4000);
    player.play(&mut encoder);
    assert_onsets(&player, &[0, 2500]);
    assert_eq!(player.position, 4000 * 48);
}

#[test]
fn silence_makes_small_packets() {
    let mut encoder = encoder(48_000, 2);
    encoder.finish(3_600_000);
    let size: usize = encoder.packets.iter().map(|packet| packet.data.len()).sum();
    assert!(encoder.packets.len() < 30_100 && size < 430_000, "{size}");
}

/// Plays hours of beeps from a device whose clock is wrong by `error`. Returns the largest difference, in milliseconds.
fn drift(rate: u32, error: f64, hours: f64) -> f64 {
    let mut encoder = encoder(rate, 1);
    let mut player = Player::new(&encoder, 0);
    let len = u64::from(rate / 50);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = (hours * 3600.0 * 50.0) as u64;
    let mut worst: f64 = 0.0;
    let mut beep_count = 0;
    for i in 0..count {
        // The clock is read at the start of the block, a little late.
        let time = (i * len) as f64 / (f64::from(rate) * (1.0 + error)) * 1000.0;
        #[allow(clippy::cast_possible_truncation)]
        let time = time as i64 + (i * 7919 % 5) as i64;
        encoder.push(&beeps(rate, 1, i * len..(i + 1) * len), time, |encoder| {
            player.play(encoder)
        });
        for onset in player.onsets.drain(..player.onsets.len().saturating_sub(1)) {
            let expected = f64::from(beep_count) / (1.0 + error) * 1000.0;
            worst = worst.max((onset as f64 / 48.0 - expected).abs());
            beep_count += 1;
        }
    }
    assert!((f64::from(beep_count) + 1.0 - hours * 3600.0).abs() < 1.0);
    assert!(player.holes.is_empty());
    worst
}

#[test]
fn a_wrong_clock_is_corrected() {
    // 90 seconds are enough for a difference of 36 ms without the correction.
    for error in [-0.0004, 0.0004] {
        let worst = drift(48_000, error, 0.025);
        assert!(worst < 12.0, "{worst} ms");
    }
}

#[test]
#[ignore = "takes minutes, and needs --release"]
fn a_wrong_clock_is_corrected_for_hours() {
    std::thread::scope(|scope| {
        for (rate, error) in [(48_000, 0.00005), (48_000, -0.00005), (44_100, 0.00005)] {
            scope.spawn(move || {
                let worst = drift(rate, error, 8.0);
                assert!(worst < 10.0, "{worst} ms");
            });
        }
    });
}

#[test]
fn silence_can_have_the_size_of_other_packets() {
    for channels in [1, 2] {
        let format = AudioFormat::new(SampleFormat::S16, 48_000, channels).unwrap();
        let decode = |packet: &[u8]| {
            let mut samples = vec![1.0; 960 * format.channels() as usize];
            let mut decoder = Decoder::new(SampleRate::Hz48000, super::channels(format));
            assert_eq!(decoder.decode(packet, &mut samples).unwrap(), 960);
            samples
        };
        let expected = decode(&silent_packet(format, 1));
        assert!(expected.iter().all(|sample: &f32| sample.abs() < 1e-6));
        for size in (5..1300).chain([5000]) {
            let packet = pad(silent_packet(format, 1), size);
            assert_eq!(packet.len(), size);
            assert_eq!(decode(&packet), expected, "{size}");
        }
    }
}
