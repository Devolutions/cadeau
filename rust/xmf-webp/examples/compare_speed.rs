//! Times the decoding of WebP files, against libwebp.
//!
//! ```powershell
//! $env:WEBP_REFERENCE_LIBRARY = 'C:\path\to\libwebp.dll'
//! cargo run --release -p xmf-webp --example compare_speed -- picture.webp
//! ```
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

use support::Reference;
use xmf_webp::Decoder;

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

fn main() {
    let reference = Reference::load();
    println!(
        "{:<24} {:>10}   {:>17}   {:>17}   ratio",
        "", "size", "libwebp, ms", "ours, ms"
    );
    for path in env::args().skip(1) {
        let file = fs::read(&path).expect("the file can be read");
        let decoder = Decoder::new(&file).expect("this is a WebP file");
        let (width, height) = (decoder.width() as usize, decoder.height() as usize);
        let mut pixels = [vec![0; width * height * 4], vec![0; width * height * 4]];
        let [ours, theirs] = &mut pixels;
        let [reference, ours] = time(&mut [
            &mut || assert!(reference.decode_into(black_box(&file), theirs, width * 4)),
            &mut || decoder.decode(black_box(ours), width * 4).expect("the file is valid"),
        ]);
        println!(
            "{:<24} {:>10}   {:>8.3} {:>8.3}   {:>8.3} {:>8.3}   {:.2}",
            Path::new(&path).file_stem().unwrap_or_default().to_string_lossy(),
            format!("{width}x{height}"),
            reference.0,
            reference.1,
            ours.0,
            ours.1,
            ours.1 / reference.1
        );
    }
}
