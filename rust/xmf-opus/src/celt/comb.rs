//! The filter that changes how strong the harmonics of a voice or an instrument are.

use super::mode::OVERLAP;
use wide::f32x4;

pub(super) const MIN_PERIOD: usize = 15;
pub(super) const MAX_PERIOD: usize = 1024;
const TAPS: [[f32; 3]; 3] = [
    [0.306_640_625, 0.217_041_015_6, 0.129_638_671_9],
    [0.463_867_187_5, 0.268_066_406_2, 0.0],
    [0.799_804_687_5, 0.100_097_656_2, 0.0],
];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Comb {
    pub(super) period: usize,
    pub(super) gain: f32,
    pub(super) tapset: usize,
}

impl Comb {
    fn taps(&self) -> [f32; 3] {
        TAPS[self.tapset].map(|tap| self.gain * tap)
    }

    fn with_min_period(mut self) -> Self {
        self.period = self.period.max(MIN_PERIOD);
        self
    }
}

/// Adds the filtered `past` to `y`. `past` starts two samples before the period.
#[inline(always)]
fn add(y: &mut [f32], past: &[f32], taps: [f32; 3]) {
    let past = &past[..y.len() + 4];
    let [t0, t1, t2] = taps.map(f32x4::splat);
    let mut chunks = y.chunks_exact_mut(4);
    let mut i = 0;
    for y in &mut chunks {
        let past = &past[i..i + 8];
        let load = |i: usize| super::vectors::load(&past[i..]);
        let value = (super::vectors::load(y) + t0 * load(2)) + (t1 * (load(3) + load(1)) + t2 * (load(4) + load(0)));
        y.copy_from_slice(&value.to_array());
        i += 4;
    }
    for y in chunks.into_remainder() {
        *y = (*y + taps[0] * past[i + 2]) + (taps[1] * (past[i + 3] + past[i + 1]) + taps[2] * (past[i + 4] + past[i]));
        i += 1;
    }
}

/// Goes from the filter `from` to the filter `to`, following the window.
#[inline(always)]
fn add_both(y: &mut [f32], past_from: &[f32], past_to: &[f32], from: [f32; 3], to: [f32; 3], window: &[f32]) {
    let len = y.len();
    let (past_from, past_to, window) = (&past_from[..len + 4], &past_to[..len + 4], &window[..len]);
    for i in 0..len {
        let f = window[i] * window[i];
        let g = 1.0 - f;
        y[i] = y[i]
            + g * from[0] * past_from[i + 2]
            + g * from[1] * (past_from[i + 3] + past_from[i + 1])
            + g * from[2] * (past_from[i + 4] + past_from[i])
            + f * to[0] * past_to[i + 2]
            + f * to[1] * (past_to[i + 3] + past_to[i + 1])
            + f * to[2] * (past_to[i + 4] + past_to[i]);
    }
}

/// Filters `x[start..start + out.len()]` into `out`, with the original samples as past.
pub(super) fn filter(x: &[f32], start: usize, out: &mut [f32], from: Comb, to: Comb, window: Option<&[f32; OVERLAP]>) {
    out.copy_from_slice(&x[start..start + out.len()]);
    if from.gain == 0.0 && to.gain == 0.0 {
        return;
    }
    let (from, to) = (from.with_min_period(), to.with_min_period());
    let mut done = 0;
    if let (Some(window), true) = (window, from != to) {
        done = OVERLAP;
        let past = |comb: Comb| &x[start - comb.period - 2..];
        add_both(&mut out[..done], past(from), past(to), from.taps(), to.taps(), window);
    }
    if to.gain != 0.0 {
        add(&mut out[done..], &x[start + done - to.period - 2..], to.taps());
    }
}

/// Filters `x[start..start + len]` in place, with the filtered samples as past.
pub(super) fn filter_in_place(x: &mut [f32], start: usize, len: usize, from: Comb, to: Comb, window: &[f32; OVERLAP]) {
    if from.gain == 0.0 && to.gain == 0.0 {
        return;
    }
    let (from, to) = (from.with_min_period(), to.with_min_period());
    let end = start + len;
    let mut position = start;
    if from != to {
        let step = from.period.min(to.period) - 2;
        while position < start + OVERLAP {
            let step = step.min(start + OVERLAP - position);
            let (past, y) = x.split_at_mut(position);
            let tail = |comb: Comb| &past[position - comb.period - 2..][..step + 4];
            add_both(
                &mut y[..step],
                tail(from),
                tail(to),
                from.taps(),
                to.taps(),
                &window[position - start..],
            );
            position += step;
        }
    }
    if to.gain == 0.0 {
        return;
    }
    // A multiple of four, if the period is long enough.
    let step = (to.period - 2) & !3;
    while position < end {
        let step = step.min(end - position);
        let (past, y) = x.split_at_mut(position);
        add(&mut y[..step], &past[position - to.period - 2..][..step + 4], to.taps());
        position += step;
    }
}
