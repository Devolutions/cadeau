//! Tells music from voices, and finds how tonal the signal is and its bandwidth, for the choices of the encoder.

mod network;
#[rustfmt::skip]
mod tables;

use crate::celt::{Complexes, Mode};
use crate::math;
use network::Network;
use std::f32::consts::FRAC_PI_2;
use std::f64::consts::PI;
use tables::{DCT, WINDOW};

/// Bands of [`Info::leak_boosts`].
pub(crate) const LEAK_BANDS: usize = 19;
const BANDS: usize = 18;
/// First bin of each band. A bin is 50 Hz.
const BAND_STARTS: [usize; BANDS + 1] = [
    4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64, 80, 96, 112, 136, 160, 192, 240,
];
/// Frames for the statistics of the energies.
const FRAMES: usize = 8;
/// 30 ms at 24 kHz
const BUFFER_LEN: usize = 720;
/// The overlap of the transforms.
const HISTORY: usize = 240;
const TRANSFORM_LEN: usize = 480;
const HALF: usize = TRANSFORM_LEN / 2;
/// Frames of 20 ms whose results are kept.
const RESULTS: usize = 100;
/// The bands that do not count for the tonality of a frame.
const SKIPPED_BANDS: usize = 9;

/// What is known about a frame.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Info {
    pub(crate) tonality: f32,
    /// Whether the high or the low frequencies are the most tonal.
    pub(crate) tonality_slope: f32,
    /// How much the signal is above the background noise.
    pub(crate) activity: f32,
    /// How likely it is music.
    pub(crate) music: f32,
    /// The least and the most likely over the next frames.
    pub(crate) music_min: f32,
    pub(crate) music_max: f32,
    /// The last band with a signal.
    pub(crate) bandwidth: usize,
    /// How likely the frame has something to hear.
    pub(crate) activity_probability: f32,
    /// How much of the energy the comb filter can change.
    pub(crate) max_pitch_ratio: f32,
    /// More bits for the bands where the quantization noise leaks, in 1/64.
    pub(crate) leak_boosts: [u8; LEAK_BANDS],
}

/// Where the results are read.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Position {
    frame: usize,
    /// In units of 2.5 ms.
    part: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Analysis {
    rate: usize,
    angles: [f32; HALF],
    angle_changes: [f32; HALF],
    /// The square of the square of the second difference of the angles.
    angle_errors: [f32; HALF],
    samples: [f32; BUFFER_LEN],
    /// Samples in the buffer, or none before the first frame.
    filled: usize,
    band_tonality: [f32; BANDS],
    tonality: f32,
    bandwidth: usize,
    energies: [[f32; BANDS]; FRAMES],
    log_energies: [[f32; BANDS]; FRAMES],
    low: [f32; BANDS],
    high: [f32; BANDS],
    mean: [f32; BANDS + 1],
    /// Cepstral coefficients of the four previous frames.
    cepstra: [[f32; 8]; 4],
    cepstrum_mean: [f32; 4],
    variances: [f32; 9],
    loudness: f32,
    quiet_part: f32,
    energy_index: usize,
    count: usize,
    /// Samples that were already analyzed.
    offset: usize,
    write: usize,
    read: Position,
    high_energy: f32,
    network: Network,
    resampler: [f32; 3],
    results: Vec<Option<Info>>,
}

fn min(a: f32, b: f32) -> f32 {
    if a < b {
        a
    } else {
        b
    }
}

fn max(a: f32, b: f32) -> f32 {
    if a > b {
        a
    } else {
        b
    }
}

/// Square root of a sum, computed with more precision.
fn sqrt(x: f64) -> f32 {
    x.sqrt() as f32
}

fn atan2(y: f32, x: f32) -> f32 {
    const A: f32 = 0.431_579_74;
    const B: f32 = 0.678_484_03;
    const C: f32 = 0.085_955_42;
    let half_turn = |negative: bool| if negative { -FRAC_PI_2 } else { FRAC_PI_2 };
    let (x2, y2) = (x * x, y * y);
    if x2 + y2 < 1e-18 {
        0.0
    } else if x2 < y2 {
        let den = (y2 + B * x2) * (y2 + C * x2);
        -x * y * (y2 + A * x2) / den + half_turn(y < 0.0)
    } else {
        let den = (x2 + B * y2) * (x2 + C * y2);
        x * y * (x2 + A * y2) / den + half_turn(y < 0.0) - half_turn(x * y < 0.0)
    }
}

/// The distance to the nearest integer, for small numbers.
fn distance_to_integer(x: f32) -> f32 {
    const MAGIC: f32 = 12_582_912.0;
    x - ((x + MAGIC) - MAGIC)
}

/// Halves the rate. Returns the energy of the high frequencies.
fn halve(state: &mut [f32; 3], out: &mut [f32], x: &[f32]) -> f32 {
    let mut energy = 0.0;
    for (out, x) in out.iter_mut().zip(x.chunks_exact(2)) {
        let change = 0.607_437_1 * (x[0] - state[0]);
        let first = state[0] + change;
        state[0] = x[0] + change;
        let change = 0.150_63 * (x[1] - state[1]);
        let low = first + state[1] + change;
        state[1] = x[1] + change;
        let change = 0.150_63 * (-x[1] - state[2]);
        let high = first + state[2] + change;
        state[2] = -x[1] + change;
        energy += high * high;
        *out = 0.5 * low;
    }
    energy
}

impl Analysis {
    /// `rate` is 16, 24 or 48 kHz.
    pub(crate) fn new(rate: usize) -> Self {
        Self {
            rate,
            angles: [0.0; HALF],
            angle_changes: [0.0; HALF],
            angle_errors: [0.0; HALF],
            samples: [0.0; BUFFER_LEN],
            filled: HISTORY,
            band_tonality: [0.0; BANDS],
            tonality: 0.0,
            bandwidth: 0,
            energies: [[0.0; BANDS]; FRAMES],
            log_energies: [[0.0; BANDS]; FRAMES],
            low: [0.0; BANDS],
            high: [0.0; BANDS],
            mean: [0.0; BANDS + 1],
            cepstra: [[0.0; 8]; 4],
            cepstrum_mean: [0.0; 4],
            variances: [0.0; 9],
            loudness: 0.0,
            quiet_part: 0.0,
            energy_index: 0,
            count: 0,
            offset: 0,
            write: 0,
            read: Position::default(),
            high_energy: 0.0,
            network: Network::default(),
            resampler: [0.0; 3],
            results: vec![None; RESULTS],
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.rate);
    }

    pub(crate) fn position(&self) -> Position {
        self.read
    }

    pub(crate) fn set_position(&mut self, position: Position) {
        self.read = position;
    }

    /// Analyzes a frame, and returns what is known about it.
    pub(crate) fn run(&mut self, pcm: &[f32], channels: usize, depth: i32) -> Option<Info> {
        let len = pcm.len() / channels;
        let step = self.rate / 50;
        let end = (len & !1).min((RESULTS - 5) * step);
        let mut offset = self.offset;
        while offset < end {
            let len = step.min(end - offset);
            self.analyze(&pcm[channels * offset..channels * (offset + len)], channels, depth);
            offset += step;
        }
        self.offset = end.saturating_sub(len);
        self.next(len)
    }

    /// Mixes the channels, and changes the rate to 24 kHz.
    fn resample(&mut self, pcm: &[f32], channels: usize, from: usize) {
        // 20 ms, repeated three times at 16 kHz
        let mut mix = [0.0f32; 960];
        let len = pcm.len() / channels;
        let mix = &mut mix[..len];
        for (mix, x) in mix.iter_mut().zip(pcm.chunks_exact(channels)) {
            *mix = 32768.0 * x[0];
            if let Some(x) = x.get(1) {
                *mix += 32768.0 * x;
            }
            *mix = if mix.is_nan() {
                0.0
            } else {
                max(-65536.0, min(65536.0, *mix))
            };
            if channels == 2 {
                *mix *= 0.5;
            }
        }
        let out = &mut self.samples[from..];
        let energy = match self.rate {
            48_000 => halve(&mut self.resampler, out, mix),
            24_000 => {
                out[..len].copy_from_slice(mix);
                0.0
            }
            _ => {
                let mut repeated = [0.0; 960];
                for (out, x) in repeated.chunks_exact_mut(3).zip(&*mix) {
                    out.fill(*x);
                }
                halve(&mut self.resampler, out, &repeated[..3 * len]);
                0.0
            }
        };
        self.high_energy += energy * (1.0 / 32768.0 / 32768.0);
    }

    /// Analyzes up to 20 ms.
    fn analyze(&mut self, pcm: &[f32], channels: usize, depth: i32) {
        let input_len = pcm.len() / channels;
        let len = input_len * 24_000 / self.rate;
        let room = BUFFER_LEN - self.filled;
        let split = channels * (len.min(room) * self.rate / 24_000);
        self.resample(&pcm[..split], channels, self.filled);
        if len < room {
            self.filled += len;
            return;
        }
        let high_energy = self.high_energy;
        let index = self.write;
        self.write = (self.write + 1) % RESULTS;
        let mut loudest = 0.0f32;
        for x in &self.samples {
            loudest = max(loudest, x.abs());
        }
        let silence = loudest <= 1.0 / (1 << depth) as f32;

        // Two frames, in the real and imaginary parts
        let fft = &Mode::get().transforms[0].fft;
        let mut spectrum = Complexes::new();
        let (re, im) = spectrum.parts_mut();
        for (i, &position) in fft.order.iter().enumerate() {
            let window = WINDOW[i.min(TRANSFORM_LEN - 1 - i)];
            re[usize::from(position)] = fft.scale * (window * self.samples[i]);
            im[usize::from(position)] = fft.scale * (window * self.samples[HALF + i]);
        }
        self.samples.copy_within(BUFFER_LEN - HISTORY.., 0);
        self.high_energy = 0.0;
        self.resample(&pcm[split..], channels, HISTORY);
        self.filled = HISTORY + len - room;
        if silence {
            self.results[index] = self.results[(index + RESULTS - 1) % RESULTS];
            return;
        }
        fft.run(&mut spectrum);
        let (re, im) = spectrum.parts();
        self.results[index] = self.study(re, im, high_energy, depth);
    }

    fn study(&mut self, re: &[f32], im: &[f32], high_energy: f32, depth: i32) -> Option<Info> {
        let first_frames = |most: usize| 1.0 / (1 + self.count).min(most) as f32;
        let alpha = first_frames(10);
        let alpha_loudness = first_frames(25);
        let alpha_mean = if self.count <= 1 { 1.0 } else { first_frames(100) };
        let (tonality, noisiness) = self.compare_angles(re, im);
        let bin_energy = |i: usize| {
            let j = TRANSFORM_LEN - i;
            re[i] * re[i] + re[j] * re[j] + im[i] * im[i] + im[j] * im[j]
        };
        const SCALE: f32 = 1.0 / 32768.0 / 32768.0;
        const HALF_LOG2_E: f32 = 0.5 * 1.442_695;
        let ln = |x: f32| math::ln(f64::from(x + 1e-10)) as f32;
        let mut info = Info::default();

        // Statistics of each band
        let mut log2 = [0.0f32; BANDS + 1];
        let (r, i) = (2.0 * re[0], 2.0 * im[0]);
        let mut energy = r * r + i * i;
        for i in 1..4 {
            energy += bin_energy(i);
        }
        log2[0] = HALF_LOG2_E * ln(SCALE * energy);
        let mut logs = [0.0f32; BANDS];
        let mut band_tonality = [0.0f32; BANDS];
        let (mut frame_tonality, mut max_tonality, mut slope) = (0.0f32, 0.0f32, 0.0f32);
        let (mut frame_noisiness, mut stationarity, mut relative) = (0.0f32, 0.0f32, 0.0f32);
        let mut loudness = 0.0f32;
        for band in 0..BANDS {
            let (mut e, mut tonal, mut noisy) = (0.0f32, 0.0f32, 0.0f32);
            for i in BAND_STARTS[band]..BAND_STARTS[band + 1] {
                let energy = SCALE * bin_energy(i);
                e += energy;
                tonal += energy * max(0.0, tonality[i]);
                noisy += energy * 2.0 * (0.5 - noisiness[i]);
            }
            if !(e < 1e9) {
                return None;
            }
            self.energies[self.energy_index][band] = e;
            frame_noisiness += noisy / (1e-15 + e);
            loudness += sqrt(f64::from(e + 1e-10));
            let log = ln(e);
            logs[band] = log;
            log2[band + 1] = HALF_LOG2_E * log;
            self.log_energies[self.energy_index][band] = log;
            let (low, high) = (&mut self.low[band], &mut self.high[band]);
            if self.count == 0 {
                *low = log;
                *high = log;
            }
            if f64::from(*high) > f64::from(*low) + 7.5 {
                if *high - log > log - *low {
                    *high -= 0.01;
                } else {
                    *low += 0.01;
                }
            }
            if log > *high {
                *high = log;
                *low = max(*high - 15.0, *low);
            } else if log < *low {
                *low = log;
                *high = min(*low + 15.0, *high);
            }
            relative += (log - *low) / (1e-5 + (*high - *low));

            let (mut amplitudes, mut squares) = (0.0f32, 0.0f32);
            for energies in &self.energies {
                amplitudes += sqrt(f64::from(energies[band]));
                squares += energies[band];
            }
            let mut stable = min(0.99, amplitudes / sqrt(1e-15 + f64::from(FRAMES as f32 * squares)));
            stable *= stable;
            stable *= stable;
            stationarity += stable;
            band_tonality[band] = max(tonal / (1e-15 + e), stable * self.band_tonality[band]);
            frame_tonality += band_tonality[band];
            if band >= BANDS - SKIPPED_BANDS {
                frame_tonality -= band_tonality[band + SKIPPED_BANDS - BANDS];
            }
            let distance = band as f32 - BANDS as f32;
            max_tonality = max(max_tonality, (1.0 + 0.03 * distance) * frame_tonality);
            slope += band_tonality[band] * (band as f32 - 8.0);
        }
        self.band_tonality = band_tonality;
        info.leak_boosts = leak_boosts(&log2);
        let variability = self.variability();
        self.find_bandwidth(&mut info, &bin_energy, high_energy, alpha_mean, depth);

        let loudness = 20.0 * math::log10(f64::from(loudness)) as f32;
        self.loudness = max(self.loudness - 0.003, loudness);
        self.quiet_part *= 1.0 - alpha_loudness;
        if loudness < self.loudness - 30.0 {
            self.quiet_part += alpha_loudness;
        }
        let mut cepstrum = [0.0f32; 8];
        let mut middle = [0.0f32; 8];
        for (i, dct) in DCT.chunks_exact(16).enumerate() {
            for (band, dct) in dct.iter().enumerate() {
                cepstrum[i] += dct * logs[band];
                middle[i] += dct * 0.5 * (self.high[band] + self.low[band]);
            }
        }
        stationarity /= BANDS as f32;
        relative /= BANDS as f32;
        if self.count < 10 {
            relative = 0.5;
        }
        frame_noisiness /= BANDS as f32;
        info.activity = frame_noisiness + (1.0 - frame_noisiness) * relative;
        info.tonality = max(max_tonality / (BANDS - SKIPPED_BANDS) as f32, self.tonality * 0.8);
        self.tonality = info.tonality;
        info.tonality_slope = slope / 64.0;
        self.energy_index = (self.energy_index + 1) % FRAMES;
        self.count = (self.count + 1).min(10_000);

        let mut features = self.cepstrum_features(&cepstrum, &middle, alpha);
        features[18] = variability - 0.78;
        features[20] = info.tonality - 0.154_723;
        features[21] = info.activity - 0.724_643;
        features[22] = stationarity - 0.743_717;
        features[23] = info.tonality_slope + 0.069_216;
        features[24] = self.quiet_part - 0.067_93;
        [info.music, info.activity_probability] = self.network.run(&features);
        Some(info)
    }

    /// How tonal and how noisy each bin is, from how regular its angle is.
    fn compare_angles(&mut self, re: &[f32], im: &[f32]) -> ([f32; HALF], [f32; HALF]) {
        let mut tonality = [0.0f32; HALF];
        let mut last_tonality = [0.0f32; HALF];
        let mut noisiness = [0.0f32; HALF];
        let turns = (0.5 / PI) as f32;
        let factor = 640.0 * (PI * PI * PI * PI) as f32;
        for i in 1..HALF {
            let j = TRANSFORM_LEN - i;
            let angle1 = turns * atan2(im[i] - im[j], re[i] + re[j]);
            let change1 = angle1 - self.angles[i];
            let error1 = distance_to_integer(change1 - self.angle_changes[i]);
            let angle2 = turns * atan2(re[j] - re[i], im[i] + im[j]);
            let change2 = angle2 - angle1;
            let error2 = distance_to_integer(change2 - change1);
            noisiness[i] = error1.abs() + error2.abs();
            let fourth_power = |x: f32| (x * x) * (x * x);
            let (error1, error2) = (fourth_power(error1), fourth_power(error2));
            let average = 0.25 * (self.angle_errors[i] + error1 + 2.0 * error2);
            tonality[i] = 1.0 / (1.0 + factor * average) - 0.015;
            last_tonality[i] = 1.0 / (1.0 + factor * error2) - 0.015;
            self.angles[i] = angle2;
            self.angle_changes[i] = change2;
            self.angle_errors[i] = error2;
        }
        for i in 2..HALF - 1 {
            let last = min(last_tonality[i], max(last_tonality[i - 1], last_tonality[i + 1]));
            tonality[i] = 0.9 * max(tonality[i], last - 0.1);
        }
        (tonality, noisiness)
    }

    /// How different the spectra of the last frames are.
    fn variability(&self) -> f32 {
        let mut sum = 0.0f32;
        for (i, a) in self.log_energies.iter().enumerate() {
            let mut nearest = 1e15f32;
            for (j, b) in self.log_energies.iter().enumerate() {
                if i != j {
                    let mut distance = 0.0;
                    for (a, b) in a.iter().zip(b) {
                        distance += (a - b) * (a - b);
                    }
                    nearest = min(nearest, distance);
                }
            }
            sum += nearest;
        }
        sqrt(f64::from(sum / FRAMES as f32 / BANDS as f32))
    }

    fn find_bandwidth(
        &mut self,
        info: &mut Info,
        bin_energy: &dyn Fn(usize) -> f32,
        high_energy: f32,
        alpha: f32,
        depth: i32,
    ) {
        let mut bandwidth = 0;
        let mut mask = 0.0f32;
        let mut masked = [false; BANDS + 1];
        let mut loudest = 0.0f32;
        let mut noise = 5.7e-4 / (1 << (depth - 8).max(0)) as f32;
        noise *= noise;
        let (mut below_pitch, mut above_pitch) = (0.0f32, 0.0f32);
        for band in 0..BANDS {
            let (start, end) = (BAND_STARTS[band], BAND_STARTS[band + 1]);
            let mut energy = 0.0;
            for i in start..end {
                energy += bin_energy(i);
            }
            let energy = 1.0 / 32768.0 / 32768.0 * energy;
            loudest = max(loudest, energy);
            if start < 64 {
                below_pitch += energy;
            } else {
                above_pitch += energy;
            }
            self.mean[band] = max((1.0 - alpha) * self.mean[band], energy);
            let most = max(energy, self.mean[band]);
            let width = (end - start) as f32;
            if energy * 1e9 > loudest && (most > 3.0 * noise * width || energy > noise * width) {
                bandwidth = band + 1;
            }
            masked[band] = energy < if self.bandwidth > band { 0.01 } else { 0.05 } * mask;
            mask = max(0.05 * mask, energy);
        }
        if self.rate == 48_000 {
            // What the change of rate took away
            let energy = high_energy * (1.0 / 3600.0);
            let ratio = if self.bandwidth == 20 { 10.0 } else { 30.0 };
            above_pitch += energy;
            self.mean[BANDS] = max((1.0 - alpha) * self.mean[BANDS], energy);
            let most = max(energy, self.mean[BANDS]);
            if most > 3.0 * ratio * noise * 160.0 || energy > ratio * noise * 160.0 {
                bandwidth = 20;
            }
            masked[BANDS] = energy < if self.bandwidth == 20 { 0.01 } else { 0.05 } * mask;
        }
        info.max_pitch_ratio = if above_pitch > below_pitch {
            below_pitch / above_pitch
        } else {
            1.0
        };
        if bandwidth == 20 && masked[BANDS] {
            bandwidth -= 2;
        } else if bandwidth > 0 && bandwidth <= BANDS && masked[bandwidth - 1] {
            bandwidth -= 1;
        }
        if self.count <= 2 {
            bandwidth = 20;
        }
        info.bandwidth = bandwidth;
        self.bandwidth = bandwidth;
    }

    /// The inputs of the network that come from the cepstrum.
    fn cepstrum_features(&mut self, cepstrum: &[f32; 8], middle: &[f32; 8], alpha: f32) -> [f32; 25] {
        const BIAS: [f32; 9] = [
            5.684_947, 3.475_288, 1.770_634, 1.599_784, 3.773_215, 2.163_313, 1.260_756, 1.116_868, 1.918_795,
        ];
        let [m0, m1, m2, m3] = self.cepstra;
        let mut features = [0.0f32; 25];
        for i in 0..4 {
            features[i] = -0.122_99 * (cepstrum[i] + m3[i]) + 0.491_95 * (m0[i] + m2[i]) + 0.696_93 * m1[i]
                - 1.4349 * self.cepstrum_mean[i];
            self.cepstrum_mean[i] = (1.0 - alpha) * self.cepstrum_mean[i] + alpha * cepstrum[i];
            features[4 + i] = 0.632_46 * (cepstrum[i] - m3[i]) + 0.316_23 * (m0[i] - m2[i]);
        }
        for i in 0..3 {
            features[8 + i] = 0.534_52 * (cepstrum[i] + m3[i]) - 0.267_26 * (m0[i] + m2[i]) - 0.534_52 * m1[i];
        }
        if self.count > 5 {
            for (variance, feature) in self.variances.iter_mut().zip(&features) {
                *variance = (1.0 - alpha) * *variance + alpha * feature * feature;
            }
        }
        for i in 0..4 {
            features[i] = cepstrum[i] - middle[i];
        }
        self.cepstra = [*cepstrum, m0, m1, m2];
        for i in 0..9 {
            features[11 + i] = sqrt(f64::from(self.variances[i])) - BIAS[i];
        }
        features
    }

    /// Reads what is known about the next `len` samples.
    pub(crate) fn next(&mut self, len: usize) -> Option<Info> {
        /// How much a change between voice and music costs.
        const TRANSITION: f32 = 10.0;
        let after = |position: usize, count: usize| (position + count) % RESULTS;
        let before = |position: usize| (position + RESULTS - 1) % RESULTS;
        let mut position = self.read.frame;
        let lookahead = (self.write + RESULTS - self.read.frame) % RESULTS;
        self.read.part += len / (self.rate / 400);
        self.read.frame = after(self.read.frame, self.read.part / 8);
        self.read.part %= 8;
        // The second part of a long frame is more useful.
        if len > self.rate / 50 && position != self.write {
            position = after(position, 1);
        }
        if position == self.write {
            position = before(position);
        }
        let first = position;
        let mut info = self.results[position]?;
        let result = |position: usize| self.results[position].unwrap_or_default();

        let mut tonality_max = info.tonality;
        let mut tonality_sum = info.tonality;
        let mut count = 1;
        let mut span = 6;
        for _ in 0..3 {
            position = after(position, 1);
            if position == self.write {
                break;
            }
            let other = result(position);
            tonality_max = max(tonality_max, other.tonality);
            tonality_sum += other.tonality;
            count += 1;
            info.bandwidth = info.bandwidth.max(other.bandwidth);
            span -= 1;
        }
        position = first;
        // The bandwidth of quiet frames is not reliable.
        for _ in 0..span {
            position = before(position);
            if position == self.write {
                break;
            }
            info.bandwidth = info.bandwidth.max(result(position).bandwidth);
        }
        info.tonality = max(tonality_sum / count as f32, tonality_max - 0.2);

        // The results come after a delay, because the network looks at the past.
        let (mut music, mut voice) = (first, first);
        if lookahead > 15 {
            music = after(music, 5);
            voice = after(voice, 1);
        }
        let activity = result(voice).activity_probability;
        let (mut lowest, mut highest) = (1.0f32, 0.0f32);
        let mut weight = max(0.1, activity);
        let mut sum = max(0.1, activity) * result(music).music;
        loop {
            music = after(music, 1);
            if music == self.write {
                break;
            }
            voice = after(voice, 1);
            if voice == self.write {
                break;
            }
            let other = result(voice).activity_probability;
            lowest = min((sum - TRANSITION * (activity - other)) / weight, lowest);
            highest = max((sum + TRANSITION * (activity - other)) / weight, highest);
            weight += max(0.1, other);
            sum += max(0.1, other) * result(music).music;
        }
        info.music = sum / weight;
        lowest = max(min(sum / weight, lowest), 0.0);
        highest = min(max(sum / weight, highest), 1.0);
        if lookahead < 10 {
            // Not enough of the future: uses the past.
            let (mut low, mut high) = (lowest, highest);
            position = first;
            for _ in 0..self.count.saturating_sub(1).min(15) {
                position = before(position);
                low = min(low, result(position).music);
                high = max(high, result(position).music);
            }
            low = max(0.0, low - 0.1 * activity);
            high = min(1.0, high + 0.1 * activity);
            let part = 1.0 - 0.1 * lookahead as f32;
            lowest += part * (low - lowest);
            highest += part * (high - highest);
        }
        info.music_min = lowest;
        info.music_max = highest;
        Some(info)
    }
}

/// Finds where the energy of a band leaks into its neighbors, because of the short overlap of the codec.
fn leak_boosts(log2: &[f32; BANDS + 1]) -> [u8; LEAK_BANDS] {
    const OFFSET: f32 = 2.5;
    let slope = |band: usize| 2.0 * (BAND_STARTS[band] - BAND_STARTS[band - 1]) as f32 / 4.0;
    let mut from = [0.0f32; BANDS + 1];
    let mut to = [0.0f32; BANDS + 1];
    from[0] = log2[0];
    to[0] = log2[0] - OFFSET;
    for band in 1..=BANDS {
        from[band] = min(from[band - 1] + slope(band), log2[band]);
        to[band] = max(to[band - 1] - slope(band), log2[band] - OFFSET);
    }
    for band in (0..BANDS - 1).rev() {
        from[band] = min(from[band + 1] + slope(band + 1), from[band]);
        to[band] = max(to[band + 1] - slope(band + 1), to[band]);
    }
    std::array::from_fn(|band| {
        let boost = max(0.0, to[band] - log2[band]) + max(0.0, log2[band] - (from[band] + OFFSET));
        (0.5 + f64::from(64.0 * boost)).floor().min(255.0) as u8
    })
}
