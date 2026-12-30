//! A small neural network, with a layer that has a memory.

use super::tables::{
    DENSE_BIAS, DENSE_WEIGHTS, GATED_BIAS, GATED_RECURRENT_WEIGHTS, GATED_WEIGHTS, OUTPUT_BIAS, OUTPUT_WEIGHTS,
};

const STATE: usize = 24;
const SCALE: f32 = 1.0 / 128.0;

#[derive(Clone, Debug, Default)]
pub(super) struct Network {
    state: [f32; STATE],
}

/// An approximation of the hyperbolic tangent.
fn tanh(x: f32) -> f32 {
    let x2 = x * x;
    let num = (0.608_630_42 * x2 + 96.392_36) * x2 + 952.528;
    let den = (11.886_009 * x2 + 413.368) * x2 + 952.724;
    (num * x / den).max(-1.0).min(1.0)
}

fn sigmoid(x: f32) -> f32 {
    0.5 + 0.5 * tanh(0.5 * x)
}

/// Adds the inputs with their weights. `stride` is the number of weights of each input.
fn accumulate<const N: usize>(out: &mut [f32; N], weights: &[i8], stride: usize, inputs: &[f32]) {
    for (weights, x) in weights.chunks(stride).zip(inputs) {
        for (out, weight) in out.iter_mut().zip(weights) {
            *out += f32::from(*weight) * x;
        }
    }
}

fn biases<const N: usize>(biases: &[i8]) -> [f32; N] {
    std::array::from_fn(|i| f32::from(biases[i]))
}

impl Network {
    pub(super) fn run(&mut self, features: &[f32; 25]) -> [f32; 2] {
        let mut dense = biases::<32>(&DENSE_BIAS);
        accumulate(&mut dense, &DENSE_WEIGHTS, 32, features);
        let dense = dense.map(|x| tanh(x * SCALE));

        let gate = |part: usize, state: &[f32; STATE]| {
            let mut out = biases::<STATE>(&GATED_BIAS[part * STATE..]);
            accumulate(&mut out, &GATED_WEIGHTS[part * STATE..], 3 * STATE, &dense);
            accumulate(&mut out, &GATED_RECURRENT_WEIGHTS[part * STATE..], 3 * STATE, state);
            out.map(|x| SCALE * x)
        };
        let update = gate(0, &self.state).map(sigmoid);
        let keep = gate(1, &self.state).map(sigmoid);
        let kept = std::array::from_fn(|i| self.state[i] * keep[i]);
        let new = gate(2, &kept).map(tanh);
        for (i, state) in self.state.iter_mut().enumerate() {
            *state = update[i] * *state + (1.0 - update[i]) * new[i];
        }

        let mut output = biases::<2>(&OUTPUT_BIAS);
        accumulate(&mut output, &OUTPUT_WEIGHTS, 2, &self.state);
        output.map(|x| sigmoid(x * SCALE))
    }
}
