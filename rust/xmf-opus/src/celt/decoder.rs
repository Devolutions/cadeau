//! The CELT decoder.

use super::bands::{self, next_random, Spectrum};
use super::coder::Spread;
use super::comb::{self, Comb};
use super::energy;
use super::lpc;
use super::mdct;
use super::mode::{
    band_len, band_start, BandValues, Mode, BAND_COUNT, MAX_FRAME_LEN, MAX_LOG_BLOCKS, OVERLAP, PREEMPHASIS, SHORT_LEN,
};
use super::pitch;
use super::rate::{self, Request, BIT};
use super::tables::{SPREAD_ICDF, TAPSET_ICDF, TRIM_ICDF};
use super::time_change;
use super::vq::renormalize;
use crate::range::RangeDecoder;

/// Samples that the decoder keeps, without the overlap.
const HISTORY: usize = 2048;
const MAX_PITCH: usize = 720;
const MIN_PITCH: usize = 100;
const LPC_ORDER: usize = 24;
/// The energy of silence.
const SILENCE: f32 = -28.0;

/// What the last frame was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameKind {
    None,
    Normal,
    /// Replaced by noise.
    Noise,
    /// Replaced by repeating the last period.
    Periodic,
}

/// The frame has errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CorruptFrame;

/// The parts of the state that a reset clears.
#[derive(Clone, Debug)]
struct State {
    seed: u32,
    pitch: usize,
    /// Duration of the last loss, in units of 2.5 ms.
    loss_duration: usize,
    last_frame: FrameKind,
    /// Replaces lost frames by noise, because there is not enough history.
    skip_pitch: bool,
    comb: Comb,
    old_comb: Comb,
    /// Whether the overlap was not folded after a replaced frame.
    needs_fold: bool,
    deemphasis: [f32; 2],
    energies: BandValues,
    /// Energies of the two previous frames.
    previous: [BandValues; 2],
    background: BandValues,
    lpc: [[f32; LPC_ORDER]; 2],
    /// Decoded samples for each channel, followed by the overlap.
    memory: Vec<[f32; HISTORY + OVERLAP]>,
}

impl State {
    fn new(channels: usize) -> Self {
        Self {
            seed: 0,
            pitch: 0,
            loss_duration: 0,
            last_frame: FrameKind::None,
            skip_pitch: true,
            comb: Comb::default(),
            old_comb: Comb::default(),
            needs_fold: false,
            deemphasis: [0.0; 2],
            energies: [[0.0; BAND_COUNT]; 2],
            previous: [[[SILENCE; BAND_COUNT]; 2]; 2],
            background: [[0.0; BAND_COUNT]; 2],
            lpc: [[0.0; LPC_ORDER]; 2],
            memory: vec![[0.0; HISTORY + OVERLAP]; channels],
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Decoder {
    mode: &'static Mode,
    /// Output channels.
    channels: usize,
    /// 48 kHz divided by the output rate.
    downsample: usize,
    /// Channels of the stream.
    pub(crate) stream_channels: usize,
    /// First band: 0, or 17 for hybrid frames.
    pub(crate) start: usize,
    /// End of the bands.
    pub(crate) end: usize,
    /// Never inverts the phase of a channel, which is better for a later mix to mono.
    pub(crate) no_inversion: bool,
    state: State,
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

impl Decoder {
    pub(crate) fn new(channels: usize, downsample: usize) -> Self {
        Self {
            mode: Mode::get(),
            channels,
            downsample,
            stream_channels: channels,
            start: 0,
            end: BAND_COUNT,
            no_inversion: channels == 1,
            state: State::new(channels),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.state = State::new(self.channels);
    }

    /// The state of the range coder after the last frame.
    pub(crate) fn final_range(&self) -> u32 {
        self.state.seed
    }

    /// The period of the last frame, at 48 kHz.
    pub(crate) fn pitch(&self) -> usize {
        self.state.comb.period
    }

    /// Decodes a frame of `120 << log_blocks` samples at 48 kHz, or replaces a lost one.
    ///
    /// With `accumulate`, adds the samples to those of `out`.
    pub(crate) fn decode(
        &mut self,
        range: Option<&mut RangeDecoder<'_>>,
        log_blocks: usize,
        out: &mut [f32],
        accumulate: bool,
    ) -> Result<(), CorruptFrame> {
        debug_assert!(log_blocks <= MAX_LOG_BLOCKS);
        let len = SHORT_LEN << log_blocks;
        match range {
            Some(range) if range.len() > 1 => {
                self.decode_frame(range, log_blocks);
                self.deemphasize(len, out, accumulate);
                let state = &mut self.state;
                state.loss_duration = 0;
                state.last_frame = FrameKind::Normal;
                state.needs_fold = false;
                if range.tell() > 8 * range.len() as i32 {
                    return Err(CorruptFrame);
                }
            }
            _ => {
                self.conceal(log_blocks);
                self.deemphasize(len, out, accumulate);
            }
        }
        Ok(())
    }

    fn decode_frame(&mut self, range: &mut RangeDecoder<'_>, log_blocks: usize) {
        let (start, end, channels) = (self.start, self.end, self.stream_channels);
        let len = SHORT_LEN << log_blocks;
        let state = &mut self.state;
        if state.loss_duration == 0 {
            state.skip_pitch = false;
        }
        if channels == 1 {
            let [left, right] = &mut state.energies;
            for (left, right) in left.iter_mut().zip(right) {
                *left = max(*left, *right);
            }
        }
        let mut total_bits = range.len() as i32 * 8;
        let mut tell = range.tell();
        let silence = tell >= total_bits || (tell == 1 && range.bit_logp(15));
        if silence {
            range.skip_to_end();
            tell = total_bits;
        }
        let mut comb = Comb::default();
        if start == 0 && tell + 16 <= total_bits {
            if range.bit_logp(1) {
                let octave = range.uint(6);
                comb.period = ((16 << octave) + range.bits(4 + octave) - 1) as usize;
                let gain = range.bits(3);
                if range.tell() + 2 <= total_bits {
                    comb.tapset = range.icdf(&TAPSET_ICDF, 2);
                }
                comb.gain = 0.09375 * (gain + 1) as f32;
            }
            tell = range.tell();
        }
        let mut transient = false;
        if log_blocks > 0 && tell + 3 <= total_bits {
            transient = range.bit_logp(3);
            tell = range.tell();
        }
        let intra = tell + 3 <= total_bits && range.bit_logp(3);
        if !intra && state.loss_duration != 0 {
            state.lower_energies(start, end, log_blocks);
        }
        energy::decode_coarse(&mut state.energies, start, end, intra, channels, log_blocks, range);
        let time_changes = decode_time_changes(start, end, transient, log_blocks, range);
        let mut spread = Spread::Normal;
        if range.tell() + 4 <= total_bits {
            spread = Spread::from_symbol(range.icdf(&SPREAD_ICDF, 5));
        }

        let caps = rate::caps(log_blocks, channels);
        let mut boosts = [0; BAND_COUNT];
        let mut boost_logp = 6;
        total_bits *= BIT;
        let mut tell = range.tell_frac() as i32;
        for band in start..end {
            let width = (channels * band_len(band, log_blocks)) as i32;
            let step = (width * BIT).min(width.max(6 * BIT));
            let mut logp = boost_logp;
            let mut boost = 0;
            while tell + logp * BIT < total_bits && boost < caps[band] {
                let more = range.bit_logp(logp as u32);
                tell = range.tell_frac() as i32;
                if !more {
                    break;
                }
                boost += step;
                total_bits -= step;
                logp = 1;
            }
            boosts[band] = boost;
            if boost > 0 {
                boost_logp = (boost_logp - 1).max(2);
            }
        }
        let trim = if tell + 6 * BIT <= total_bits {
            range.icdf(&TRIM_ICDF, 7) as i32
        } else {
            5
        };
        let frame_bits = range.len() as i32 * 8 * BIT;
        let mut bits = frame_bits - range.tell_frac() as i32 - 1;
        let anti_collapse_bits = if transient && log_blocks >= 2 && bits >= (log_blocks as i32 + 2) * BIT {
            BIT
        } else {
            0
        };
        bits -= anti_collapse_bits;
        let request = Request {
            start,
            end,
            boosts: &boosts,
            caps: &caps,
            trim,
            intensity: 0,
            dual_stereo: false,
            total: bits,
            channels,
            log_blocks,
            previous: 0,
            signal_bandwidth: 0,
        };
        let allocation = rate::allocate(&request, range);
        energy::decode_fine(&mut state.energies, start, end, &allocation.fine, channels, range);

        let mut spectrum = [[0.0; MAX_FRAME_LEN]; 2];
        let frame = bands::FrameBands {
            start,
            end,
            channels,
            log_blocks,
            transient,
            spread,
            allocation: &allocation,
            time_changes: &time_changes,
            total_bits: frame_bits - anti_collapse_bits,
            no_inversion: self.no_inversion,
            amplitudes: &[[0.0; BAND_COUNT]; 2],
            search_angles: false,
        };
        let masks = bands::code(&frame, &mut spectrum, &mut state.seed, range);
        let anti_collapse = anti_collapse_bits > 0 && range.bits(1) != 0;
        let bits_left = range.len() as i32 * 8 - range.tell();
        energy::decode_final(
            &mut state.energies,
            start,
            end,
            &allocation.fine,
            &allocation.low_priority,
            bits_left,
            channels,
            range,
        );
        if anti_collapse {
            bands::anti_collapse(
                &mut spectrum,
                &masks,
                log_blocks,
                channels,
                start..end,
                &state.energies,
                [&state.previous[0], &state.previous[1]],
                &allocation.shape,
                state.seed,
                false,
            );
        }
        if silence {
            for energies in state.energies.iter_mut().take(channels) {
                energies.fill(SILENCE);
            }
        }

        state.advance(len, self.mode);
        let effective_end = if silence { start } else { end };
        self.synthesize(&spectrum, effective_end, channels, transient, silence, log_blocks);
        let state = &mut self.state;
        for memory in &mut state.memory {
            let from = HISTORY - len;
            let window = &self.mode.window;
            comb::filter_in_place(memory, from, SHORT_LEN, state.old_comb, state.comb, window);
            if log_blocks != 0 {
                comb::filter_in_place(memory, from + SHORT_LEN, len - SHORT_LEN, state.comb, comb, window);
            }
        }
        state.old_comb = if log_blocks != 0 { comb } else { state.comb };
        state.comb = comb;

        if channels == 1 {
            state.energies[1] = state.energies[0];
        }
        if transient {
            for (previous, energies) in state.previous[0]
                .iter_mut()
                .flatten()
                .zip(state.energies.iter().flatten())
            {
                *previous = min(*previous, *energies);
            }
        } else {
            state.previous[1] = state.previous[0];
            state.previous[0] = state.energies;
        }
        let max_increase = (state.loss_duration + (1 << log_blocks)).min(160) as f32 * 0.001;
        for (background, energies) in state
            .background
            .iter_mut()
            .flatten()
            .zip(state.energies.iter().flatten())
        {
            *background = min(*background + max_increase, *energies);
        }
        for channel in 0..2 {
            for band in (0..start).chain(end..BAND_COUNT) {
                state.energies[channel][band] = 0.0;
                state.previous[0][channel][band] = SILENCE;
                state.previous[1][channel][band] = SILENCE;
            }
        }
        state.seed = range.final_range();
    }

    /// Makes the samples of a frame from its spectrum.
    fn synthesize(
        &mut self,
        spectrum: &Spectrum,
        end: usize,
        stream_channels: usize,
        transient: bool,
        silence: bool,
        log_blocks: usize,
    ) {
        let len = SHORT_LEN << log_blocks;
        let mode = self.mode;
        let (blocks, block_len, transform) = if transient {
            (1 << log_blocks, SHORT_LEN, &mode.transforms[MAX_LOG_BLOCKS])
        } else {
            (1, len, &mode.transforms[MAX_LOG_BLOCKS - log_blocks])
        };
        let energies = &self.state.energies;
        let (start, downsample) = (self.start, self.downsample);
        let mut frequencies = [0.0; MAX_FRAME_LEN];
        let frequencies = &mut frequencies[..len];
        let denormalize = |channel: usize, out: &mut [f32]| {
            if silence {
                out.fill(0.0);
            } else {
                bands::denormalize(
                    &spectrum[channel],
                    out,
                    &energies[channel],
                    start,
                    end,
                    log_blocks,
                    downsample,
                );
            }
        };
        let channels = self.state.memory.len();
        for (channel, memory) in self.state.memory.iter_mut().enumerate() {
            if channels == 1 && stream_channels == 2 {
                let mut right = [0.0; MAX_FRAME_LEN];
                let right = &mut right[..len];
                denormalize(0, frequencies);
                denormalize(1, right);
                for (left, right) in frequencies.iter_mut().zip(right) {
                    *left = 0.5 * *left + 0.5 * *right;
                }
            } else if channel < stream_channels {
                denormalize(channel, frequencies);
            }
            for block in 0..blocks {
                let out = &mut memory[HISTORY - len + block * block_len..];
                mdct::backward(mode, transform, &frequencies[block..], blocks, out);
            }
        }
    }

    /// Replaces a lost frame.
    fn conceal(&mut self, log_blocks: usize) {
        let len = SHORT_LEN << log_blocks;
        let state = &mut self.state;
        let kind = if state.loss_duration >= 40 || self.start != 0 || state.skip_pitch {
            FrameKind::Noise
        } else {
            FrameKind::Periodic
        };
        if kind == FrameKind::Noise {
            state.advance(len, self.mode);
            let decay = if state.loss_duration == 0 { 1.5 } else { 0.5 };
            let mut spectrum = [[0.0; MAX_FRAME_LEN]; 2];
            for channel in 0..self.channels {
                for band in self.start..self.end {
                    let energy = &mut state.energies[channel][band];
                    *energy = max(state.background[channel][band], *energy - decay);
                }
            }
            for spectrum in spectrum.iter_mut().take(self.channels) {
                for band in self.start..self.end {
                    let x = &mut spectrum[band_start(band, log_blocks)..band_start(band + 1, log_blocks)];
                    for x in x.iter_mut() {
                        state.seed = next_random(state.seed);
                        *x = (state.seed as i32 >> 20) as f32;
                    }
                    renormalize(x, 1.0);
                }
            }
            self.synthesize(&spectrum, self.end, self.channels, false, false, log_blocks);
            let state = &mut self.state;
            state.comb.period = state.comb.period.max(comb::MIN_PERIOD);
            state.old_comb.period = state.old_comb.period.max(comb::MIN_PERIOD);
            for memory in &mut state.memory {
                let from = HISTORY - len;
                let window = &self.mode.window;
                comb::filter_in_place(memory, from, SHORT_LEN, state.old_comb, state.comb, window);
                if log_blocks != 0 {
                    comb::filter_in_place(
                        memory,
                        from + SHORT_LEN,
                        len - SHORT_LEN,
                        state.comb,
                        state.comb,
                        window,
                    );
                }
            }
            state.old_comb = state.comb;
            state.needs_fold = false;
            state.skip_pitch = true;
        } else {
            state.repeat(len, self.mode);
            state.needs_fold = true;
        }
        let state = &mut self.state;
        state.loss_duration = (state.loss_duration + (1 << log_blocks)).min(10_000);
        state.last_frame = kind;
    }

    /// Writes the samples, without the emphasis of the high frequencies.
    fn deemphasize(&mut self, len: usize, out: &mut [f32], accumulate: bool) {
        const SCALE: f32 = 1.0 / 32768.0;
        /// Prevents very small numbers, which are slow.
        const VERY_SMALL: f32 = 1e-30;
        let state = &mut self.state;
        let from = HISTORY - len;
        if let ([left, right], 1) = (&mut state.memory[..], self.downsample) {
            let [mut m0, mut m1] = state.deemphasis;
            let channels = left[from..HISTORY].iter().zip(&right[from..HISTORY]);
            let frames = out.chunks_exact_mut(2).zip(channels);
            if accumulate {
                for (out, (left, right)) in frames {
                    let y0 = left + m0 + VERY_SMALL;
                    let y1 = right + m1 + VERY_SMALL;
                    m0 = PREEMPHASIS * y0;
                    m1 = PREEMPHASIS * y1;
                    out[0] += SCALE * y0;
                    out[1] += SCALE * y1;
                }
            } else {
                for (out, (left, right)) in frames {
                    let y0 = left + VERY_SMALL + m0;
                    let y1 = right + VERY_SMALL + m1;
                    m0 = PREEMPHASIS * y0;
                    m1 = PREEMPHASIS * y1;
                    out[0] = SCALE * y0;
                    out[1] = SCALE * y1;
                }
            }
            state.deemphasis = [m0, m1];
            return;
        }
        for (channel, (memory, m)) in state.memory.iter().zip(&mut state.deemphasis).enumerate() {
            let mut outs = out[channel..].iter_mut().step_by(self.channels);
            for x in memory[from..HISTORY].chunks_exact(self.downsample) {
                let mut first = 0.0;
                for (i, x) in x.iter().enumerate() {
                    let y = if accumulate && self.downsample == 1 {
                        x + *m + VERY_SMALL
                    } else {
                        x + VERY_SMALL + *m
                    };
                    *m = PREEMPHASIS * y;
                    if i == 0 {
                        first = y;
                    }
                }
                if let Some(out) = outs.next() {
                    *out = if accumulate {
                        *out + SCALE * first
                    } else {
                        SCALE * first
                    };
                }
            }
        }
    }
}

impl State {
    /// After a loss, energies that went up are not a good prediction.
    fn lower_energies(&mut self, start: usize, end: usize, log_blocks: usize) {
        let missing = (self.loss_duration >> log_blocks).min(10);
        let safety = match log_blocks {
            0 => 1.5,
            1 => 0.5,
            _ => 0.0,
        };
        for channel in 0..2 {
            for band in start..end {
                let e0 = self.energies[channel][band];
                let e1 = self.previous[0][channel][band];
                let e2 = self.previous[1][channel][band];
                let energy = if e0 < max(e1, e2) {
                    let slope = min(max(e1 - e0, 0.5 * (e2 - e0)), 2.0);
                    max(-20.0, e0 - max(0.0, (1 + missing) as f32 * slope))
                } else {
                    min(min(e0, e1), e2)
                };
                self.energies[channel][band] = energy - safety;
            }
        }
    }

    /// Makes room for a frame.
    fn advance(&mut self, len: usize, mode: &Mode) {
        for memory in &mut self.memory {
            memory.copy_within(len.., 0);
            if !self.needs_fold {
                continue;
            }
            // The overlap after a repeated period is not that of a transform.
            let inverse = |comb: Comb| Comb {
                gain: -comb.gain,
                ..comb
            };
            let mut overlap = [0.0; OVERLAP];
            let from = HISTORY - len;
            comb::filter(
                memory,
                from,
                &mut overlap,
                inverse(self.old_comb),
                inverse(self.comb),
                None,
            );
            for i in 0..OVERLAP / 2 {
                let j = OVERLAP - 1 - i;
                memory[from + i] = mode.window[i] * overlap[j] + mode.window[j] * overlap[i];
            }
        }
    }

    /// Replaces a lost frame by repeating the last period.
    fn repeat(&mut self, len: usize, mode: &Mode) {
        const MAX_PERIOD: usize = comb::MAX_PERIOD;
        let first = self.last_frame != FrameKind::Periodic;
        let mut fade = 0.8;
        if first {
            fade = 1.0;
            let mut half = [0.0; HISTORY / 2];
            let channels = [&self.memory[0][..], &self.memory[self.memory.len() - 1][..]];
            pitch::downsample(&channels[..self.memory.len()], &mut half);
            let offset = pitch::search(
                &half[MAX_PITCH / 2..],
                &half,
                HISTORY - MAX_PITCH,
                MAX_PITCH - MIN_PITCH,
            );
            self.pitch = MAX_PITCH - offset;
        }
        let pitch = self.pitch;
        let excitation_len = (2 * pitch).min(MAX_PERIOD);
        for (memory, lpc) in self.memory.iter_mut().zip(&mut self.lpc) {
            let mut samples = [0.0; MAX_PERIOD + LPC_ORDER];
            samples.copy_from_slice(&memory[HISTORY - MAX_PERIOD - LPC_ORDER..HISTORY]);
            if first {
                let mut autocorrelation = [0.0; LPC_ORDER + 1];
                lpc::autocorrelate(&samples[LPC_ORDER..], Some(&mode.window), &mut autocorrelation);
                autocorrelation[0] *= 1.0001;
                for (i, value) in autocorrelation.iter_mut().enumerate().skip(1) {
                    *value -= *value * (0.008 * 0.008) * i as f32 * i as f32;
                }
                *lpc = lpc::coefficients(&autocorrelation);
            }
            let mut excitation = [0.0; MAX_PERIOD];
            let excitation = &mut excitation[..excitation_len];
            lpc::residual(&samples[MAX_PERIOD - excitation_len..], lpc, excitation);

            // How the energy changes between the last two periods
            let half = excitation_len / 2;
            let mut energies = [1.0, 1.0];
            let last = &excitation[excitation_len - half..];
            let before = &excitation[excitation_len - 2 * half..][..half];
            for (last, before) in last.iter().zip(before) {
                energies[0] += last * last;
                energies[1] += before * before;
            }
            let decay = (min(energies[0], energies[1]) / energies[1]).sqrt();

            memory.copy_within(len..HISTORY, 0);
            let new_len = len + OVERLAP;
            let from = HISTORY - len;
            let mut attenuation = fade * decay;
            let mut energy_before = 0.0;
            let mut position = 0;
            for i in 0..new_len {
                if position >= pitch {
                    position -= pitch;
                    attenuation *= decay;
                }
                memory[from + i] = attenuation * excitation[excitation_len - pitch + position];
                let sample = memory[from - pitch + position];
                energy_before += sample * sample;
                position += 1;
            }
            lpc::synthesize(&mut memory[from - LPC_ORDER..], lpc);

            // The filter may give too much energy.
            let new = &mut memory[from..];
            let mut energy_after = 0.0;
            for x in &*new {
                energy_after += x * x;
            }
            if !(energy_before > 0.2 * energy_after) {
                new.fill(0.0);
            } else if energy_before < energy_after {
                let ratio = ((energy_before + 1.0) / (energy_after + 1.0)).sqrt();
                let (overlap, rest) = new.split_at_mut(OVERLAP);
                for (x, w) in overlap.iter_mut().zip(&mode.window) {
                    *x *= 1.0 - w * (1.0 - ratio);
                }
                for x in rest {
                    *x *= ratio;
                }
            }
        }
    }
}

fn decode_time_changes(
    start: usize,
    end: usize,
    transient: bool,
    log_blocks: usize,
    range: &mut RangeDecoder<'_>,
) -> [i32; BAND_COUNT] {
    let mut budget = range.len() as i32 * 8;
    let mut tell = range.tell();
    let mut logp = if transient { 2 } else { 4 };
    let select_bit = log_blocks > 0 && tell + logp < budget;
    budget -= i32::from(select_bit);
    let mut current = false;
    let mut changed = false;
    let mut flags = [false; BAND_COUNT];
    for flag in &mut flags[start..end] {
        if tell + logp <= budget {
            current ^= range.bit_logp(logp as u32);
            tell = range.tell();
            changed |= current;
        }
        *flag = current;
        logp = if transient { 4 } else { 5 };
    }
    let select = select_bit
        && time_change(log_blocks, transient, false, changed) != time_change(log_blocks, transient, true, changed)
        && range.bit_logp(1);
    let mut changes = [0; BAND_COUNT];
    for (change, flag) in changes[start..end].iter_mut().zip(&flags[start..end]) {
        *change = time_change(log_blocks, transient, select, *flag);
    }
    changes
}
