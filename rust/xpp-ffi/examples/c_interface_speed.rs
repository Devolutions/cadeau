//! Times the C functions of this crate against those of the C library, for many sizes and layouts of images.
//!
//! ```powershell
//! $env:XPP_REFERENCE_LIBRARY = 'C:\path\to\xppref.dll'
//! cargo run --release -p xpp-ffi --example c_interface_speed -- [size=1920x1080] [layout=aligned] [case=copy] [mode=cold] [threads=1]
//! ```
//!
//! Prints a table with tabs between the columns. The times are in ms for a call: the best one, then the median.
//!
//! - `size`, `layout` and `case` select a part of the measurements. `case` is a part of the names, such as `compare`.
//! - `mode=cold` reads other memory before each call, so that the images are not in the caches. Otherwise they are, as far as
//!   they fit.
//! - `mode=paced` waits before each call, as a program that shows some images per second. The threads then sleep in between.
//! - `mode=read` adds the time to read the whole result once after each call.
//! - `mode=noise` times the C library against itself. The ratios are then the noise of the measurements.
//! - `threads` is how many threads each call can use, for both libraries. By default, each one chooses.
//!
//! Each library makes a few calls in a row, then the other one, so that other work on the computer slows both equally. The
//! first call of each turn is not counted: the threads of Halide leave the images in the caches of other cores.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.
#![allow(clippy::print_stdout)] // This is the output of the program.

#[path = "../tests/support/mod.rs"]
mod support;

use core::hint::black_box;
use core::ops::Range;
use std::time::{Duration, Instant};
use std::{env, thread};

use support::{call_compare, call_join, call_packed, call_split, reference, Functions, Memory, Noise, Place, RUST};
use xpp_ffi::{Xpp_ThreadsSet, XPP_SUCCESS};

const SIZES: [(usize, usize); 17] = [
    (1, 1),
    (2, 2),
    (3, 3),
    (4, 4),
    (8, 8),
    (16, 16),
    (33, 20),
    (64, 64),
    (100, 37),
    (320, 200),
    (640, 480),
    (1280, 720),
    (1920, 1080),
    (1920, 1200),
    (2560, 1440),
    (3840, 2160),
    (7680, 4320),
];

/// How long to time each case.
const DURATION: Duration = Duration::from_millis(120);
/// The fewest measurements of a case, for each library.
const MIN_SAMPLES: usize = 20;
/// Measurements in a row with the same library.
const SAMPLES_PER_TURN: usize = 5;
/// The shortest measurement, much longer than the precision of the clock. Short calls are repeated.
const MIN_SAMPLE: Duration = Duration::from_micros(40);
/// The time between two calls with `mode=paced`.
const PAUSE: Duration = Duration::from_millis(8);
/// Larger than the caches.
const OTHER_MEMORY: usize = 128 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    InCaches,
    NotInCaches,
    Paced,
    ReadResult,
    Noise,
}

/// Where the images are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Rows without space between them, that start at a multiple of 16 bytes if the size allows it.
    Aligned,
    /// The first row starts at a multiple of 16 bytes, with some space after each row.
    Padded,
    /// One pixel after a multiple of 16 bytes.
    Unaligned,
    /// A part of an image of 1920x1080 pixels.
    Region,
}

impl Layout {
    const ALL: [(&'static str, Self); 4] = [
        ("aligned", Self::Aligned),
        ("padded", Self::Padded),
        ("unaligned", Self::Unaligned),
        ("region", Self::Region),
    ];
}

/// Gives a place to each image, one after the other.
struct Images {
    layout: Layout,
    /// The offset of an address that is a multiple of [`ALIGNMENT`].
    aligned: usize,
    end: usize,
}

/// Aligned images start at a multiple of this.
const ALIGNMENT: usize = 64;

impl Images {
    fn place(&mut self, pixel: usize, width: usize, height: usize) -> Place {
        let row_len = pixel * width;
        let (offset, step) = match self.layout {
            Layout::Aligned => (0, row_len),
            Layout::Padded => (0, row_len + 12 * pixel),
            Layout::Unaligned => (pixel, row_len),
            Layout::Region => (pixel * 101, pixel * 1920),
        };
        let start = self.aligned + (self.end - self.aligned).next_multiple_of(ALIGNMENT) + offset;
        self.end = start + step * height + 64;
        let step = i32::try_from(step).expect("small step");
        Place { start, step }
    }
}

/// How long the calls of a library took.
struct Times<'a> {
    functions: &'a Functions,
    calls_per_sample: u32,
    samples: Vec<Duration>,
}

impl Times<'_> {
    /// Returns the best time and the median, in ms.
    fn summary(mut self) -> [f64; 2] {
        self.samples.sort();
        let calls = f64::from(self.calls_per_sample);
        [self.samples[0], self.samples[self.samples.len() / 2]].map(|time| time.as_secs_f64() * 1000.0 / calls)
    }
}

struct Timer {
    c: Functions,
    size: (usize, usize),
    layout: &'static str,
    case: String,
    mode: Mode,
}

impl Timer {
    /// Times both libraries. `result` is what `call` writes.
    fn time(&self, case: &str, memory: &mut Memory, result: &Range<usize>, call: impl Fn(&Functions, &mut Memory)) {
        if !case.contains(&self.case) || (self.mode == Mode::ReadResult && result.is_empty()) {
            return;
        }
        let is_cold = self.mode == Mode::NotInCaches;
        let is_single = is_cold || self.mode == Mode::Paced;
        let other_memory = vec![1u64; if is_cold { OTHER_MEMORY / 8 } else { 0 }];
        let mut sample = |functions: &Functions, calls: u32| {
            black_box(other_memory.iter().sum::<u64>());
            if self.mode == Mode::Paced {
                thread::sleep(PAUSE);
            }
            let start = Instant::now();
            for _ in 0..calls {
                call(black_box(functions), memory);
                if self.mode == Mode::ReadResult {
                    black_box(memory.sum(result));
                }
            }
            start.elapsed()
        };

        let first = if self.mode == Mode::Noise { &self.c } else { &RUST };
        let mut libraries = [first, &self.c].map(|functions| {
            let mut calls_per_sample = 1;
            while !is_single && sample(functions, calls_per_sample) < MIN_SAMPLE {
                calls_per_sample *= 2;
            }
            Times {
                functions,
                calls_per_sample,
                samples: Vec::new(),
            }
        });
        let start = Instant::now();
        while start.elapsed() < DURATION || libraries[0].samples.len() < MIN_SAMPLES {
            for library in &mut libraries {
                sample(library.functions, 1);
                for _ in 0..SAMPLES_PER_TURN {
                    library
                        .samples
                        .push(sample(library.functions, library.calls_per_sample));
                }
            }
        }

        let [rust, c] = libraries.map(Times::summary);
        println!(
            "{case}\t{}x{}\t{}\t{:.7}\t{:.7}\t{:.7}\t{:.7}\t{:.3}\t{:.3}",
            self.size.0,
            self.size.1,
            self.layout,
            rust[0],
            rust[1],
            c[0],
            c[1],
            rust[0] / c[0],
            rust[1] / c[1]
        );
    }
}

fn time_all(timer: &Timer, layout: Layout) {
    let (width, height) = timer.size;
    let int = |value: usize| i32::try_from(value).expect("small image");
    let unsigned = |value: usize| u32::try_from(value).expect("small image");
    let (size, signed_size) = ((unsigned(width), unsigned(height)), (int(width), int(height)));

    let place_all = |aligned: usize| {
        let mut images = Images {
            layout,
            aligned,
            end: aligned,
        };
        let bgra = [(); 2].map(|()| images.place(4, width, height));
        let words = [(); 3].map(|()| images.place(2, width, height));
        // YCbCr rounds the size of the small planes up, and YCoCg rounds it down.
        let half = (width.div_ceil(2), height.div_ceil(2));
        let bytes = [(width, height), half, half].map(|(width, height)| images.place(1, width, height));
        (bgra, words, bytes, images.end)
    };
    let (.., end) = place_all(ALIGNMENT);
    let mut memory = Memory::noise(&mut Noise::new(1), end);
    let ([first, second], words, bytes, _) = place_all(memory.at(0).align_offset(ALIGNMENT));
    for y in 0..height {
        for x in 0..width {
            // C divides by the alpha.
            let offset = first.row(y) + 4 * x + 3;
            memory.set_byte(offset, memory.byte(offset).max(1));
        }
    }
    // Realistic planes to join.
    assert_eq!(
        call_split(RUST.bgra_to_ycocg, &mut memory, first, words, size),
        XPP_SUCCESS
    );
    assert_eq!(
        call_split(RUST.bgra_to_ycbcr420, &mut memory, first, bytes, size),
        XPP_SUCCESS
    );
    let all_of = |place: Place, pixel: usize, height: usize| {
        let step = usize::try_from(place.step).expect("positive step");
        place.start..place.start + step * height.saturating_sub(1) + pixel * width
    };
    let to_bgra = all_of(second, 4, height);
    let to_words = words[0].start..all_of(words[2], 2, height).end;
    let to_bytes = bytes[0].start..all_of(bytes[1], 1, height.div_ceil(2)).end;

    if layout == Layout::Region {
        // Only for the functions that are used on parts of a screen.
        time_moves(timer, &mut memory, [first, second], signed_size);
        time_comparisons(timer, &mut memory, [first, second]);
        return;
    }

    // The conversions first, because the others change the images.
    type Split = fn(&Functions, &mut Memory, Place, [Place; 3], [Place; 3], (u32, u32));
    let splits: [(&str, &Range<usize>, Split); 4] = [
        ("BGRA to A710", &to_words, |functions, memory, from, words, _, size| {
            assert_eq!(
                call_split(functions.bgra_to_a710, memory, from, words, size),
                XPP_SUCCESS
            );
        }),
        ("BGRA to YCoCg", &to_words, |functions, memory, from, words, _, size| {
            assert_eq!(
                call_split(functions.bgra_to_ycocg, memory, from, words, size),
                XPP_SUCCESS
            );
        }),
        (
            "BGRA to YCoCg 4:2:0",
            &to_bytes,
            |functions, memory, from, _, bytes, size| {
                assert_eq!(
                    call_split(functions.bgra_to_ycocg420, memory, from, bytes, size),
                    XPP_SUCCESS
                );
            },
        ),
        (
            "BGRA to YCbCr 4:2:0",
            &to_bytes,
            |functions, memory, from, _, bytes, size| {
                assert_eq!(
                    call_split(functions.bgra_to_ycbcr420, memory, from, bytes, size),
                    XPP_SUCCESS
                );
            },
        ),
    ];
    for (case, result, call) in splits {
        timer.time(case, &mut memory, result, |functions, memory| {
            call(functions, memory, first, words, bytes, size);
        });
    }
    timer.time("A710 to BGRA", &mut memory, &to_bgra, |functions, memory| {
        assert_eq!(
            call_join(functions.a710_to_bgra, memory, words, second, size),
            XPP_SUCCESS
        );
    });
    timer.time("YCoCg to BGRA", &mut memory, &to_bgra, |functions, memory| {
        assert_eq!(
            call_join(functions.ycocg_to_bgra, memory, words, second, size),
            XPP_SUCCESS
        );
    });
    // The Halide code refuses a width below 2.
    if width > 1 {
        let even = (size.0 & !1, size.1 & !1);
        timer.time("YCoCg 4:2:0 to BGRA", &mut memory, &to_bgra, |functions, memory| {
            assert_eq!(
                call_join(functions.ycocg420_to_bgra, memory, bytes, second, even),
                XPP_SUCCESS
            );
        });
    }
    timer.time("YCbCr 4:2:0 to BGRA", &mut memory, &to_bgra, |functions, memory| {
        assert_eq!(
            call_join(functions.ycbcr420_to_bgra, memory, bytes, second, size),
            XPP_SUCCESS
        );
    });
    timer.time("multiply alpha", &mut memory, &to_bgra, |functions, memory| {
        assert_eq!(
            call_packed(functions.multiply_alpha, memory, [first, second], size),
            XPP_SUCCESS
        );
    });
    timer.time("unmultiply alpha", &mut memory, &to_bgra, |functions, memory| {
        assert_eq!(
            call_packed(functions.unmultiply_alpha, memory, [first, second], size),
            XPP_SUCCESS
        );
    });
    time_moves(timer, &mut memory, [first, second], signed_size);
    time_comparisons(timer, &mut memory, [first, second]);
    if layout != Layout::Padded {
        time_math(timer, &mut memory, words[0].start, signed_size);
    }
}

fn time_moves(timer: &Timer, memory: &mut Memory, [first, second]: [Place; 2], (width, height): (i32, i32)) {
    let bytes = usize::try_from(width * 4).expect("positive");
    let result = second.start..second.row(timer.size.1 - 1) + bytes;
    timer.time("copy", memory, &result, |functions, memory| {
        let (from, to) = (memory.at(first.start), memory.at(second.start));
        // SAFETY: Both images are inside of the memory.
        let status = unsafe { (functions.copy)(to, second.step, 0, 0, width, height, from, first.step, 0, 0) };
        assert_eq!(status, XPP_SUCCESS);
    });
    let distance = if height > 8 { 8 } else { 0 };
    for (case, from, to) in [("move up", distance, 0), ("move down", 0, distance)] {
        timer.time(case, memory, &(0..0), |functions, memory| {
            let data = memory.at(first.start);
            let height = height - distance;
            // SAFETY: Both rectangles are inside of the image, which is inside of the memory.
            let status = unsafe { (functions.move_rect)(data, first.step, 0, to, width, height, 0, from) };
            assert_eq!(status, XPP_SUCCESS);
        });
    }
    if width > 8 {
        timer.time("move right", memory, &(0..0), |functions, memory| {
            let data = memory.at(first.start);
            // SAFETY: Same as above.
            let status = unsafe { (functions.move_rect)(data, first.step, 8, 0, width - 8, height, 0, 0) };
            assert_eq!(status, XPP_SUCCESS);
        });
    }
}

fn time_comparisons(timer: &Timer, memory: &mut Memory, images: [Place; 2]) {
    let [first, second] = images;
    let (width, height) = timer.size;
    let row_len = width * 4;
    let copy_with = |memory: &mut Memory, change: u8| {
        for y in 0..height {
            for x in 0..row_len {
                let value = memory.byte(first.row(y) + x) ^ change;
                memory.set_byte(second.row(y) + x, value);
            }
        }
    };
    let int = |value: usize| i32::try_from(value).expect("small image");
    let sizes = [(int(width), int(height)), (int(row_len), int(height))];
    let time_both = |memory: &mut Memory, name: &str, expected: i32| {
        timer.time(
            &format!("compare32 {name}"),
            memory,
            &(0..0),
            |functions: &Functions, memory: &mut Memory| {
                assert_eq!(call_compare(functions.compare32, memory, images, sizes[0]).0, expected);
            },
        );
        timer.time(
            &format!("compare8 {name}"),
            memory,
            &(0..0),
            |functions: &Functions, memory: &mut Memory| {
                assert_eq!(call_compare(functions.compare8, memory, images, sizes[1]).0, expected);
            },
        );
    };

    copy_with(memory, 0);
    time_both(memory, "equal", 0);
    let places = [
        ("first pixel", 0, 0),
        ("middle pixel", width / 2, height / 2),
        ("last pixel", width - 1, height - 1),
    ];
    for (name, x, y) in places {
        let offset = second.row(y) + 4 * x;
        let value = memory.byte(offset);
        memory.set_byte(offset, value ^ 1);
        time_both(memory, name, 1);
        memory.set_byte(offset, value);
    }
    copy_with(memory, 255);
    time_both(memory, "all pixels", 1);
}

fn time_math(timer: &Timer, memory: &mut Memory, values: usize, (width, height): (i32, i32)) {
    for (case, factor) in [
        ("multiply by 3", 3),
        ("divide by 3", 3),
        ("divide by 7", 7),
        ("divide by 64", 64),
    ] {
        timer.time(case, memory, &(0..0), |functions, memory| {
            let function = if case.starts_with("multiply") {
                functions.mul_c
            } else {
                functions.div_c
            };
            // SAFETY: The values are those of a plane.
            let status = unsafe { function(factor, memory.at(values).cast(), width * height) };
            assert_eq!(status, XPP_SUCCESS);
        });
    }
}

fn main() {
    let (mut wanted_size, mut wanted_layout, mut case, mut mode) = (None, None, String::new(), Mode::InCaches);
    for argument in env::args().skip(1) {
        let (name, value) = argument.split_once('=').expect("name=value");
        match (name, value) {
            ("size", size) => wanted_size = Some(size.to_owned()),
            ("layout", layout) => wanted_layout = Some(layout.to_owned()),
            ("case", part) => part.clone_into(&mut case),
            ("mode", "cold") => mode = Mode::NotInCaches,
            ("mode", "paced") => mode = Mode::Paced,
            ("mode", "read") => mode = Mode::ReadResult,
            ("mode", "noise") => mode = Mode::Noise,
            ("threads", count) => {
                // The C library reads this when it starts its threads, and has no other setting in its headers.
                env::set_var("HL_NUM_THREADS", count);
                Xpp_ThreadsSet(count.parse().expect("a number"));
            }
            _ => panic!("unknown argument {argument}"),
        }
    }
    let c = reference();
    println!("function\tsize\tlayout\tRust best ms\tRust median ms\tC best ms\tC median ms\tbest ratio\tmedian ratio");
    for (width, height) in SIZES {
        if wanted_size
            .as_ref()
            .is_some_and(|size| *size != format!("{width}x{height}"))
        {
            continue;
        }
        for (name, layout) in Layout::ALL {
            let is_other = wanted_layout.as_ref().is_some_and(|wanted| wanted != name);
            if is_other || (layout == Layout::Region && width > 640) {
                continue;
            }
            let timer = Timer {
                c,
                size: (width, height),
                layout: name,
                case: case.clone(),
                mode,
            };
            time_all(&timer, layout);
        }
    }
}
