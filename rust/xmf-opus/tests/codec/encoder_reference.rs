//! Compares the encoder with libopus, for settings that change all the time.

use std::f64::consts::TAU;
use std::thread;

use xmf_opus::{
    Application, Bandwidth, Bitrate, Channels, Decoder, Encoder, EncoderSettings, ErrorCorrection, InputSample,
    RateControl, Signal, MAX_PACKET_BYTES,
};

use crate::media::{Random, CHANNELS, MAX_PACKET_LEN, RATES};
use crate::reference::{Reference, ReferenceSample};

impl Random {
    fn choose<T: Copy>(&mut self, values: &[T]) -> T {
        values[self.below(values.len() as u32) as usize]
    }

    fn one_in(&mut self, count: u32) -> bool {
        self.below(count) == 0
    }

    /// From 0 to 1
    fn fraction(&mut self) -> f64 {
        f64::from(self.next()) / f64::from(1u32 << 31)
    }
}

/// A sound that changes several times in a second.
struct Sound {
    random: Random,
    rate: f64,
    /// Samples until the next change.
    left: u32,
    kind: u32,
    level: f64,
    frequency: f64,
    /// In turns
    phase: f64,
    low: f64,
}

impl Sound {
    fn fill(&mut self, samples: &mut [f32], channels: usize) {
        for samples in samples.chunks_exact_mut(channels) {
            if self.left == 0 {
                self.kind = self.random.below(8);
                self.left = 500 + self.random.below(self.rate as u32 / 3);
                self.level = 0.001f64.powf(self.random.fraction() * self.random.fraction());
                self.frequency = 40.0 * 256f64.powf(self.random.fraction());
            }
            self.left -= 1;
            self.phase += self.frequency / self.rate;
            let noise = 2.0 * self.random.fraction() - 1.0;
            self.low += 0.1 * (noise - self.low);
            let tone = |scale: f64| (self.phase * scale * TAU).sin();
            let voice = |scale: f64| {
                (1..12)
                    .map(|k| 0.4 * tone(scale * f64::from(k)) / f64::from(k))
                    .sum::<f64>()
            };
            let (left, right) = match self.kind {
                0 => (0.0, 0.0),
                1 => (tone(1.0), tone(1.0)),
                2 => (noise, 0.5 * noise),
                3 => (voice(1.0), voice(1.0)),
                4 if self.left % 5000 < 200 => (noise, -noise),
                4 => (0.02 * self.low, -0.02 * self.low),
                5 => (voice(1.0) + 0.1 * noise, voice(1.26)),
                6 => (3.0 * self.low, 0.1 * noise),
                _ => {
                    let volume = (f64::from(self.left % 9000) / 9000.0).powi(4);
                    (volume * voice(1.0), volume * tone(1.0))
                }
            };
            for (sample, x) in samples.iter_mut().zip([left, right]) {
                *sample = (x * self.level) as f32;
            }
        }
    }
}

fn random_settings(random: &mut Random) -> EncoderSettings {
    let bandwidths = [
        Bandwidth::Narrow,
        Bandwidth::Medium,
        Bandwidth::Wide,
        Bandwidth::SuperWide,
        Bandwidth::Full,
    ];
    let scale = 9 + random.below(10);
    let rate = 500 + random.below(1 << scale) + 40 * random.below(1000);
    EncoderSettings {
        bitrate: match random.below(12) {
            0 => Bitrate::Auto,
            1 => Bitrate::Max,
            _ => Bitrate::BitsPerSecond(rate),
        },
        rate_control: random.choose(&[
            RateControl::Variable,
            RateControl::ConstrainedVariable,
            RateControl::Constant,
        ]),
        complexity: random.below(11) as u8,
        signal: random.choose(&[Signal::Auto, Signal::Auto, Signal::Voice, Signal::Music]),
        channels: random.choose(&[None, None, None, Some(Channels::Mono)]),
        bandwidth: random.one_in(4).then(|| random.choose(&bandwidths)),
        max_bandwidth: if random.one_in(4) {
            random.choose(&bandwidths)
        } else {
            Bandwidth::Full
        },
        dtx: random.one_in(3),
        error_correction: random.choose(&[ErrorCorrection::Off, ErrorCorrection::On, ErrorCorrection::VoiceOnly]),
        loss_percent: random.choose(&[0, 0, 3, 5, 10, 30]),
        depth: random.choose(&[24, 24, 16, 8]),
        independent: random.one_in(10),
        no_phase_inversion: random.one_in(8),
    }
}

/// Makes some samples too loud, too quiet, or not numbers.
fn spoil(random: &mut Random, samples: &mut [f32]) {
    let at = random.below(samples.len() as u32) as usize;
    match random.below(12) {
        0 => samples.iter_mut().for_each(|x| *x *= 300.0),
        1 => samples.iter_mut().for_each(|x| *x *= 1e-12),
        2 => samples[at] = f32::NAN,
        3 => samples[at] = f32::INFINITY,
        4 => samples[at] = 1e30,
        _ => {}
    }
}

/// `packets` with settings that change after `steady` packets at most.
fn compare<S: ReferenceSample + InputSample>(
    seed: u64,
    packets: u32,
    steady: u32,
    spoiled: bool,
    convert: impl Fn(f32) -> S,
) {
    let reference = Reference::open();
    let mut random = Random(seed);
    let rate = random.choose(&RATES);
    let channels = random.choose(&CHANNELS);
    let application = random.choose(&[Application::Voice, Application::Audio, Application::LowDelay]);
    let mut expected_encoder = reference.encoder(rate, channels, application);
    let mut encoder = Encoder::new(rate, channels, application);
    let mut decoder = Decoder::new(rate, channels);
    let mut decoded = vec![0.0f32; MAX_PACKET_LEN * channels.count()];
    let mut sound = Sound {
        random: Random(seed + 1000),
        rate: rate.hertz() as f64,
        left: 0,
        kind: 0,
        level: 0.0,
        frequency: 0.0,
        phase: 0.0,
        low: 0.0,
    };
    let mut parts = 8;
    let mut max_len = MAX_PACKET_BYTES;
    let mut left = 0;
    for i in 0..packets {
        if left == 0 {
            left = 1 + random.below(steady);
            let settings = random_settings(&mut random);
            expected_encoder.set_settings(&settings);
            encoder.set_settings(settings);
            if random.one_in(3) {
                parts = random.choose(&[1, 2, 4, 8, 8, 8, 16, 24, 32, 40, 48]);
            }
            max_len = if random.one_in(4) {
                1 + random.below(300) as usize
            } else {
                MAX_PACKET_BYTES
            };
        }
        left -= 1;
        let mut samples = vec![0.0; rate.hertz() / 400 * parts * channels.count()];
        sound.fill(&mut samples, channels.count());
        if spoiled {
            spoil(&mut random, &mut samples);
        }
        let samples: Vec<S> = samples.into_iter().map(&convert).collect();
        let mut expected = vec![0; max_len];
        let mut packet = expected.clone();
        let expected_len = expected_encoder.encode(&samples, &mut expected);
        let len = encoder.encode(&samples, &mut packet).ok();
        let what = format!(
            "seed {seed}, packet {i}, {rate:?}, {channels:?}, {application:?}, {parts} parts, at most {max_len}, \
             {:?}",
            encoder.settings()
        );
        assert_eq!(len, expected_len, "{what}");
        let Some(len) = len else { continue };
        assert!(packet[..len] == expected[..len], "{what}");
        assert_eq!(encoder.final_range(), expected_encoder.final_range(), "{what}");
        decoder.decode(&packet[..len], &mut decoded).expect("valid packet");
        if encoder.final_range() != 0 {
            assert_eq!(decoder.final_range(), encoder.final_range(), "{what}");
        }
    }
}

fn compare_all(seeds: std::ops::Range<u64>, compare: impl Fn(u64) + Copy + Send) {
    const THREADS: u64 = 6;
    thread::scope(|scope| {
        for start in 0..THREADS {
            let seeds = seeds.clone();
            scope.spawn(move || seeds.skip(start as usize).step_by(THREADS as usize).for_each(compare));
        }
    });
}

#[test]
#[ignore = "needs libopus"]
fn changing_settings() {
    compare_all(0..150, |seed| compare::<f32>(seed, 400, 8, false, |x| x));
}

#[test]
#[ignore = "needs libopus"]
fn steady_settings() {
    compare_all(1000..1150, |seed| compare::<f32>(seed, 400, 100, false, |x| x));
}

#[test]
#[ignore = "needs libopus"]
fn integers() {
    compare_all(2000..2100, |seed| {
        compare(seed, 400, 30, false, |x| (x * 32768.0) as i16);
    });
}

#[test]
#[ignore = "needs libopus"]
fn spoiled_samples() {
    compare_all(3000..3150, |seed| compare::<f32>(seed, 400, 30, true, |x| x));
}
