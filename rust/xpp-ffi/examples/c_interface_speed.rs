//! Times the C functions of this crate against those of the C library, for the usual sizes of images.
//!
//! ```powershell
//! $env:XPP_REFERENCE_LIBRARY = 'C:\path\to\xppref.dll'
//! cargo run --release -p xpp-ffi --example c_interface_speed [size, such as 1920x1080, or all] [part of a title, or all] [cold or read]
//! ```
//!
//! Each library makes a few calls in a row, then the other one, so that other work on the computer slows both equally. The
//! first call of each turn is not counted: the threads of Halide leave the images in the caches of other cores. The images
//! are thus in the caches as far as they fit. With `cold`, other memory is read before each call, so that they are not.
//! With `read`, the time includes reading the whole result once after each call.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.
#![allow(clippy::print_stdout)] // This is the output of the program.

#[path = "../tests/support/mod.rs"]
mod support;

use core::hint::black_box;
use core::ops::Range;
use std::env;
use std::time::{Duration, Instant};

use support::{
    call_compare, call_join, call_packed, call_split, reference, Direction, Functions, Layout, Memory, Noise, RUST,
};
use xpp_ffi::XPP_SUCCESS;

/// The first two are for the changed parts of a screen.
const SIZES: [(usize, usize); 7] = [
    (64, 64),
    (320, 240),
    (1280, 720),
    (1920, 1080),
    (1920, 1200),
    (2560, 1440),
    (3840, 2160),
];
/// How long to time each function for each size.
const DURATION: Duration = Duration::from_millis(600);

const CALLS_PER_TURN: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    InCaches,
    NotInCaches,
    ReadResult,
}

type Call<'a> = &'a dyn Fn(&Functions, &mut Memory);

struct Timer {
    c: Functions,
    size: (usize, usize),
    filter: Option<String>,
    mode: Mode,
}

impl Timer {
    /// Prints the fastest and the median times of both libraries. `result` is what `call` writes.
    fn time(&self, title: &str, memory: &Memory, result: &Range<usize>, call: Call<'_>) {
        let is_filtered = self.filter.as_ref().is_some_and(|filter| !title.contains(filter));
        if is_filtered || (self.mode == Mode::ReadResult && result.is_empty()) {
            return;
        }
        let (width, height) = self.size;
        // Small images are converted many times per measure, because the clock is not precise enough.
        let is_cold = self.mode == Mode::NotInCaches;
        let calls = if is_cold {
            1
        } else {
            (500_000 / (width * height)).max(1)
        };
        let mut memory = memory.clone();
        let other_memory = vec![1u64; if is_cold { 16 << 20 } else { 0 }];
        let mut runs = [(&RUST, Vec::new()), (&self.c, Vec::new())];

        let start = Instant::now();
        while start.elapsed() < DURATION || runs[0].1.len() < 20 {
            for (functions, times) in &mut runs {
                call(functions, &mut memory);
                for _ in 0..CALLS_PER_TURN {
                    black_box(other_memory.iter().sum::<u64>());
                    let start = Instant::now();
                    for _ in 0..calls {
                        call(functions, &mut memory);
                        if self.mode == Mode::ReadResult {
                            black_box(memory.sum(result));
                        }
                    }
                    times.push(start.elapsed());
                }
            }
        }

        let [rust, c] = runs.map(|(_, mut times)| {
            times.sort();
            let calls = u32::try_from(calls).expect("few calls");
            [times[0], times[times.len() / 2]].map(|time| (time / calls).as_secs_f64() * 1000.0)
        });
        println!(
            "{width}x{height}\t{title:<22} Rust min {:.4} median {:.4}   C min {:.4} median {:.4}   ratio min {:.2} median {:.2}",
            rust[0],
            rust[1],
            c[0],
            c[1],
            rust[0] / c[0],
            rust[1] / c[1]
        );
    }
}

fn time_all(timer: &Timer) {
    let (width, height) = timer.size;
    let size = (
        u32::try_from(width).expect("small image"),
        u32::try_from(height).expect("small image"),
    );
    let signed_size = (
        i32::try_from(width).expect("small image"),
        i32::try_from(height).expect("small image"),
    );

    let mut layout = Layout::new();
    let mut image = |bytes: usize, width: usize, height: usize| layout.place(width * bytes, height, 0, Direction::Down);
    let first = image(4, width, height);
    let second = image(4, width, height);
    let words = [(); 3].map(|()| image(2, width, height));
    let bytes = [
        image(1, width, height),
        image(1, width / 2, height / 2),
        image(1, width / 2, height / 2),
    ];

    let mut memory = Memory::noise(&mut Noise::new(1), layout.len());
    for offset in (first.start + 3..first.start + width * height * 4).step_by(4) {
        // C divides by it.
        memory.set_byte(offset, memory.byte(offset).max(1));
    }
    // Realistic planes to join.
    assert_eq!(
        call_split(RUST.bgra_to_ycocg, &mut memory, first, words, size),
        XPP_SUCCESS
    );
    assert_eq!(
        call_split(RUST.bgra_to_ycocg420, &mut memory, first, bytes, size),
        XPP_SUCCESS
    );

    let mut equal = memory.clone();
    assert_eq!(
        call_packed(RUST.multiply_alpha, &mut equal, [first, first], size),
        XPP_SUCCESS
    );
    for offset in 0..width * height * 4 {
        let value = equal.byte(first.start + offset);
        equal.set_byte(second.start + offset, value);
    }
    let mut changed = equal.clone();
    for (x, y) in [(width / 4, height / 4), (width / 2, height / 2)] {
        let offset = second.row(y) + x * 4;
        changed.set_byte(offset, changed.byte(offset) ^ 1);
    }

    // The last plane is the last image.
    let (to_bgra, none) = (second.start..second.start + width * height * 4, 0..0);
    let to_words = words[0].start..words[2].start + width * height * 2;
    let to_bytes = bytes[0].start..bytes[2].start + (width / 2) * (height / 2);

    let (width, height) = signed_size;
    timer.time("copy", &memory, &to_bgra, &|functions, memory| {
        let (from, to) = (memory.at(first.start), memory.at(second.start));
        // SAFETY: Both images are inside of the memory.
        let status = unsafe { (functions.copy)(to, second.step, 0, 0, width, height, from, first.step, 0, 0) };
        assert_eq!(status, XPP_SUCCESS);
    });
    timer.time("move", &memory, &none, &|functions, memory| {
        let data = memory.at(first.start);
        // SAFETY: Both rectangles are inside of the image, which is inside of the memory.
        let status = unsafe { (functions.move_rect)(data, first.step, 0, 0, width, height - 8, 0, 8) };
        assert_eq!(status, XPP_SUCCESS);
    });
    timer.time("compare32 equal", &equal, &none, &|functions, memory| {
        assert_eq!(
            call_compare(functions.compare32, memory, [first, second], signed_size).0,
            0
        );
    });
    timer.time("compare32 changed", &changed, &none, &|functions, memory| {
        assert_eq!(
            call_compare(functions.compare32, memory, [first, second], signed_size).0,
            1
        );
    });
    timer.time("compare8 equal", &equal, &none, &|functions, memory| {
        let size = (width * 4, height);
        assert_eq!(call_compare(functions.compare8, memory, [first, second], size).0, 0);
    });
    timer.time("multiply alpha", &memory, &to_bgra, &|functions, memory| {
        assert_eq!(
            call_packed(functions.multiply_alpha, memory, [first, second], size),
            XPP_SUCCESS
        );
    });
    timer.time("unmultiply alpha", &memory, &to_bgra, &|functions, memory| {
        assert_eq!(
            call_packed(functions.unmultiply_alpha, memory, [first, second], size),
            XPP_SUCCESS
        );
    });
    timer.time("BGRA to A710", &memory, &to_words, &|functions, memory| {
        assert_eq!(
            call_split(functions.bgra_to_a710, memory, first, words, size),
            XPP_SUCCESS
        );
    });
    timer.time("A710 to BGRA", &memory, &to_bgra, &|functions, memory| {
        assert_eq!(
            call_join(functions.a710_to_bgra, memory, words, second, size),
            XPP_SUCCESS
        );
    });
    timer.time("BGRA to YCoCg", &memory, &to_words, &|functions, memory| {
        assert_eq!(
            call_split(functions.bgra_to_ycocg, memory, first, words, size),
            XPP_SUCCESS
        );
    });
    timer.time("YCoCg to BGRA", &memory, &to_bgra, &|functions, memory| {
        assert_eq!(
            call_join(functions.ycocg_to_bgra, memory, words, second, size),
            XPP_SUCCESS
        );
    });
    timer.time("BGRA to YCoCg 4:2:0", &memory, &to_bytes, &|functions, memory| {
        assert_eq!(
            call_split(functions.bgra_to_ycocg420, memory, first, bytes, size),
            XPP_SUCCESS
        );
    });
    timer.time("YCoCg 4:2:0 to BGRA", &memory, &to_bgra, &|functions, memory| {
        assert_eq!(
            call_join(functions.ycocg420_to_bgra, memory, bytes, second, size),
            XPP_SUCCESS
        );
    });
    timer.time("BGRA to YCbCr 4:2:0", &memory, &to_bytes, &|functions, memory| {
        assert_eq!(
            call_split(functions.bgra_to_ycbcr420, memory, first, bytes, size),
            XPP_SUCCESS
        );
    });
    timer.time("YCbCr 4:2:0 to BGRA", &memory, &to_bgra, &|functions, memory| {
        assert_eq!(
            call_join(functions.ycbcr420_to_bgra, memory, bytes, second, size),
            XPP_SUCCESS
        );
    });
    let (values, count) = (words[0].start, width * height);
    for (title, function) in [
        (
            "multiply values",
            (|functions| functions.mul_c) as fn(&Functions) -> support::MathFn,
        ),
        ("divide values", |functions| functions.div_c),
    ] {
        timer.time(title, &memory, &none, &|functions, memory| {
            // SAFETY: The values are those of a plane.
            let status = unsafe { function(functions)(3, memory.at(values).cast(), count) };
            assert_eq!(status, XPP_SUCCESS);
        });
    }
}

fn main() {
    let mut arguments = env::args().skip(1);
    let wanted = arguments.next().filter(|size| size != "all");
    let filter = arguments.next().filter(|title| title != "all");
    let mode = match arguments.next().as_deref() {
        Some("cold") => Mode::NotInCaches,
        Some("read") => Mode::ReadResult,
        _ => Mode::InCaches,
    };
    let c = reference();
    println!("Times in ms per image:");
    for size in SIZES {
        if wanted
            .as_ref()
            .is_some_and(|wanted| *wanted != format!("{}x{}", size.0, size.1))
        {
            continue;
        }
        let filter = filter.clone();
        time_all(&Timer { c, size, filter, mode });
    }
}
