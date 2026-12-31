//! Times the decoding of WebP files, or the compression of their pictures, against libwebp.
//!
//! ```powershell
//! $env:WEBP_REFERENCE_LIBRARY = 'C:\path\to\libwebp.dll'
//! cargo run --release -p xmf-webp --example compare_speed -- picture.webp
//! cargo run --release -p xmf-webp --example compare_speed -- --lossless=06 picture.webp
//! cargo run --release -p xmf-webp --example compare_speed -- --lossy=50,75 picture.webp
//! ```
//!
//! Lossy files are compared with the default method of libwebp and with its fastest one.
//!
//! The versions take turns, so that other work on the computer slows them all equally.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.
#![allow(clippy::print_stdout)] // This is the output of the program.

#[path = "../tests/support/mod.rs"]
mod support;

use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};
use std::{env, fs};

use support::{Config, Reference};
use xmf_webp::{encode_lossless, encode_lossy, Decoder, LosslessLevel, LossyQuality};

/// Time for each picture.
const DURATION: Duration = Duration::from_millis(600);

/// Returns the fastest and the median times of each version, in milliseconds.
fn time(versions: &mut [&mut dyn FnMut(); 2]) -> [(f64, f64); 2] {
    let mut times = [Vec::new(), Vec::new()];
    let start = Instant::now();
    while times[0].len() < 5 || start.elapsed() < DURATION {
        for (version, times) in versions.iter_mut().zip(&mut times) {
            let start = Instant::now();
            version();
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    times.map(|mut times| {
        times.sort_by(f64::total_cmp);
        (times[0], times[times.len() / 2])
    })
}

/// Settings of libwebp for a lossless level, as in `cwebp -z`.
fn lossless_config(reference: &Reference, level: u8) -> Config {
    let (method, quality) = [
        (0, 0.0),
        (1, 20.0),
        (2, 25.0),
        (3, 30.0),
        (3, 50.0),
        (4, 50.0),
        (4, 75.0),
        (4, 90.0),
        (5, 90.0),
        (6, 100.0),
    ][usize::from(level)];
    Config {
        lossless: 1,
        method,
        exact: 1,
        ..reference.config(quality)
    }
}

fn print(name: &str, (width, height): (usize, usize), times: [(f64, f64); 2]) {
    let [reference, ours] = times;
    println!(
        "{name:<24} {:>10}   {:>8.3} {:>8.3}   {:>8.3} {:>8.3}   {:.2}",
        format!("{width}x{height}"),
        reference.0,
        reference.1,
        ours.0,
        ours.1,
        ours.1 / reference.1
    );
}

fn main() {
    let reference = Reference::load();
    println!(
        "{:<24} {:>10}   {:>17}   {:>17}   ratio",
        "", "size", "libwebp, ms", "ours, ms"
    );
    // The levels and the qualities for which files are compressed. Without them, files are decoded.
    let mut levels = Vec::new();
    let mut qualities = Vec::new();
    for argument in env::args().skip(1) {
        if let Some(argument) = argument.strip_prefix("--lossless=") {
            levels = argument.bytes().map(|level| level - b'0').collect();
            continue;
        }
        if let Some(argument) = argument.strip_prefix("--lossy=") {
            let numbers = argument.split(',').map(str::parse);
            qualities = numbers.collect::<Result<_, _>>().expect("the qualities are numbers");
            continue;
        }
        let file = fs::read(&argument).expect("the file can be read");
        let name = Path::new(&argument).file_stem().unwrap_or_default().to_string_lossy();
        let decoder = Decoder::new(&file).expect("this is a WebP file");
        let (width, height) = (decoder.width(), decoder.height());
        let size = (width as usize, height as usize);
        let row_len = size.0 * 4;
        let mut pixels = [vec![0; row_len * size.1], vec![0; row_len * size.1]];
        let [ours, theirs] = &mut pixels;
        if levels.is_empty() && qualities.is_empty() {
            let times = time(&mut [
                &mut || assert!(reference.decode_into(black_box(&file), theirs, row_len)),
                &mut || decoder.decode(black_box(ours), row_len).expect("the file is valid"),
            ]);
            print(&name, size, times);
        }
        decoder.decode(ours, row_len).expect("the file is valid");
        for &level in &levels {
            let config = lossless_config(&reference, level);
            let level_of_ours = LosslessLevel::new(level).expect("levels are less than 10");
            let (mut len, mut len_of_ours) = (0, 0);
            let times = time(&mut [
                &mut || len = reference.encode(black_box(ours), width, height, &config).len(),
                &mut || {
                    let file = encode_lossless(black_box(ours), row_len, width, height, level_of_ours);
                    len_of_ours = file.expect("the picture is valid").len();
                },
            ]);
            assert_eq!(len, len_of_ours);
            print(&format!("{name}, level {level}"), size, times);
        }
        for &quality in &qualities {
            for method in [4, 0] {
                let config = Config {
                    method,
                    ..reference.config(f32::from(quality))
                };
                let quality_of_ours = LossyQuality::new(quality).expect("qualities are at most 100");
                let times = time(&mut [
                    &mut || drop(black_box(reference.encode(black_box(ours), width, height, &config))),
                    &mut || {
                        let file = encode_lossy(black_box(ours), row_len, width, height, quality_of_ours);
                        drop(black_box(file.expect("the picture is valid")));
                    },
                ]);
                print(&format!("{name}, quality {quality}, {method}"), size, times);
            }
        }
    }
}
