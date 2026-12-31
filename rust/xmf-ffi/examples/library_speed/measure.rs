//! Times the same work in both libraries, which take turns.

use core::hint::black_box;
use std::time::{Duration, Instant};

use crate::library::Functions;

/// The fewest times that all the steps run. It is even, so that each side is first as often as the other.
const MIN_ROUNDS: usize = 4;
/// The shortest measurement, much longer than the precision of the clock. Shorter calls are repeated.
const MIN_SAMPLE: Duration = Duration::from_micros(50);

/// Something that a library does in several steps, such as the encoding of some pictures.
pub(crate) trait Work {
    /// What must be done before a step, but is not measured.
    fn prepare(&mut self, _step: usize) {}

    fn run(&mut self, step: usize);

    /// How many bytes were written, or 0 if this always is the same.
    fn written(&self) -> usize {
        0
    }
}

/// Starts the work from the beginning, or returns `None` if the library cannot do it.
type Start<'a> = Box<dyn Fn(&Functions) -> Option<Box<dyn Work + 'a>> + 'a>;

pub(crate) struct Case<'a> {
    pub(crate) name: String,
    /// The difference from which it is reported, such as 0.05, or `None` if it never is.
    pub(crate) limit: Option<f64>,
    pub(crate) steps: usize,
    /// Whether a step can be run several times in a row.
    pub(crate) is_repeatable: bool,
    pub(crate) start: Start<'a>,
}

/// The result of a case, for the old library and the new one.
#[derive(Clone, Copy)]
pub(crate) struct Times {
    /// In ms, for a step.
    pub(crate) times: [f64; 2],
    pub(crate) written: [usize; 2],
}

impl Times {
    /// How much slower the new library is: 0.1 for 10%. It is negative if the new library is faster, on the same scale:
    /// -0.1 means that the old one is 10% slower.
    pub(crate) fn difference(&self) -> f64 {
        let [old, new] = self.times;
        if new >= old {
            new / old - 1.0
        } else {
            1.0 - old / new
        }
    }
}

/// Times a case for at least `duration`. The result is `None` if a library cannot do it.
///
/// The time of a step is the best one of all rounds, because other programs only make it longer. The sum of the steps
/// is then right even if each round was disturbed at another moment.
pub(crate) fn time(
    case: &Case<'_>,
    sides: &[Functions; 2],
    duration: Duration,
    machine: &mut Machine,
) -> Option<Times> {
    let mut calls = 1;
    if case.is_repeatable {
        let mut work = (case.start)(&sides[0])?;
        while sample(work.as_mut(), 0, calls) < MIN_SAMPLE {
            calls *= 2;
        }
    }

    let mut best = [(); 2].map(|()| vec![Duration::MAX; case.steps]);
    let mut written = [0; 2];
    let start = Instant::now();
    let mut round = 0;
    while round < MIN_ROUNDS || round % 2 != 0 || start.elapsed() < duration {
        machine.sample();
        // The first one to start does not always get the same memory.
        let first = round / 2 % 2;
        let mut works = [None, None];
        for side in [first, 1 - first] {
            works[side] = Some((case.start)(&sides[side])?);
        }
        for step in 0..case.steps {
            let first = (round + step) % 2;
            for side in [first, 1 - first] {
                let work = works[side].as_mut().expect("started above").as_mut();
                work.prepare(step);
                if case.is_repeatable {
                    // The other side may have left the data in other caches.
                    work.run(step);
                }
                let time = sample(work, step, calls);
                best[side][step] = best[side][step].min(time);
            }
        }
        written = works.map(|work| work.expect("started above").written());
        round += 1;
    }
    let times = best.map(|steps| {
        let all: Duration = steps.iter().sum();
        all.as_secs_f64() * 1000.0 / f64::from(calls) / steps.len() as f64
    });
    Some(Times { times, written })
}

fn sample(work: &mut dyn Work, step: usize, calls: u32) -> Duration {
    let start = Instant::now();
    for _ in 0..calls {
        work.run(step);
    }
    start.elapsed()
}

/// A piece of code that never changes, to know how much the machine was disturbed.
#[derive(Default)]
pub(crate) struct Machine {
    samples: Vec<Duration>,
}

impl Machine {
    fn sample(&mut self) {
        let start = Instant::now();
        let mut value = black_box(1u32);
        for _ in 0..100_000 {
            value = (value ^ (value >> 15)).wrapping_mul(0x2c1b_3c6d).wrapping_add(1);
        }
        black_box(value);
        self.samples.push(start.elapsed());
    }

    /// How much longer than the best time the median is and the longest tenth starts: 0 for a quiet machine.
    pub(crate) fn disturbance(mut self) -> [f64; 2] {
        self.samples.sort();
        let count = self.samples.len();
        [count / 2, count * 9 / 10].map(|index| {
            let time = self.samples.get(index).zip(self.samples.first());
            time.map_or(0.0, |(time, best)| time.as_secs_f64() / best.as_secs_f64() - 1.0)
        })
    }
}
