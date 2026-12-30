//! Makes the peaks above 1 round, instead of cutting them.

/// `state` keeps the curve of the last peak of each channel.
pub(crate) fn soft_clip(samples: &mut [f32], channels: usize, state: &mut [f32; 2]) {
    let len = samples.len() / channels;
    if len == 0 {
        return;
    }
    // One period of the curve cannot bring back more than this.
    for x in samples.iter_mut() {
        *x = x.min(2.0).max(-2.0);
    }
    let no_peak = samples.iter().all(|x| (-1.0..=1.0).contains(x));
    for (channel, state) in state.iter_mut().enumerate().take(channels) {
        let at = |i: usize| i * channels + channel;
        let x = &mut *samples;
        // Goes on with the curve of the previous samples, up to the next zero.
        let mut a = *state;
        for i in 0..len {
            let value = x[at(i)];
            if !(value * a < 0.0) {
                break;
            }
            x[at(i)] = value + a * value * value;
        }
        let first = x[at(0)];
        let mut position = 0;
        loop {
            let peak = if no_peak {
                None
            } else {
                (position..len).find(|&i| x[at(i)] > 1.0 || x[at(i)] < -1.0)
            };
            let Some(peak) = peak else {
                a = 0.0;
                break;
            };
            // The part around the peak that has the same sign
            let sample = x[at(peak)];
            let mut top = peak;
            let mut max = sample.abs();
            let mut start = peak;
            while start > 0 && sample * x[at(start - 1)] >= 0.0 {
                start -= 1;
            }
            let mut end = peak;
            while end < len && sample * x[at(end)] >= 0.0 {
                if x[at(end)].abs() > max {
                    max = x[at(end)].abs();
                    top = end;
                }
                end += 1;
            }
            let from_first = start == 0 && sample * x[at(0)] >= 0.0;
            // The curve that brings the top to 1
            a = (max - 1.0) / (max * max);
            a += a * 2.4e-7;
            if sample > 0.0 {
                a = -a;
            }
            for i in start..end {
                let value = x[at(i)];
                x[at(i)] = value + a * value * value;
            }
            if from_first && top >= 2 {
                // The previous samples did not have this curve, so this prevents a step.
                let mut offset = first - x[at(0)];
                let delta = offset / top as f32;
                for i in position..top {
                    offset -= delta;
                    x[at(i)] = (x[at(i)] + offset).min(1.0).max(-1.0);
                }
            }
            // Only values that are not numbers can stay at the same position.
            if end >= len || end == position {
                break;
            }
            position = end;
        }
        *state = a;
    }
}
