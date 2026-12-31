//! Times the decoding of JPEG files, and their encoding, against libjpeg-turbo.
//!
//! ```powershell
//! $env:JPEG_REFERENCE_LIBRARY = 'C:\path\to\turbojpeg.dll'
//! $env:JSIMD_FORCESSE2 = '1' # Without it, libjpeg-turbo uses AVX2.
//! cargo run --release -p xmf-jpeg --example compare_speed -- picture.jpg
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

use support::{Config, Reference};
use xmf_jpeg::{Decoder, Encoder, HuffmanTables, Quality};

/// Time for each picture and each way.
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

fn print(name: &str, (width, height): (u32, u32), times: [(f64, f64); 2]) {
    let [reference, ours] = times;
    println!(
        "{name:<28} {:>10}   {:>8.3} {:>8.3}   {:>8.3} {:>8.3}   {:.2} {:.2}",
        format!("{width}x{height}"),
        reference.0,
        reference.1,
        ours.0,
        ours.1,
        ours.0 / reference.0,
        ours.1 / reference.1
    );
}

fn main() {
    let reference = Reference::load();
    println!(
        "{:<28} {:>10}   {:>17}   {:>17}   ratios",
        "fastest and median times", "size", "libjpeg-turbo, ms", "ours, ms"
    );
    for path in env::args().skip(1) {
        let file = fs::read(&path).expect("the file can be read");
        let name = Path::new(&path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let decoder = Decoder::new(&file).expect("the file is valid");
        let size @ (width, height) = (decoder.width(), decoder.height());
        let stride = width as usize * 4;
        let mut pixels = [vec![0; stride * height as usize], vec![0; stride * height as usize]];
        let [theirs, ours] = &mut pixels;
        let times = time(&mut [&mut || reference.decode_into(black_box(&file), theirs), &mut || {
            let decoder = Decoder::new(black_box(&file)).expect("the file is valid");
            decoder.decode(ours, stride).expect("the file is valid");
        }]);
        assert!(theirs == ours, "{name}: the pixels are not the same");
        print(&name, size, times);

        for (quality, subsampling, tables) in [
            (75, support::Subsampling::S420, HuffmanTables::Optimized),
            (75, support::Subsampling::S420, HuffmanTables::Standard),
            (90, support::Subsampling::S444, HuffmanTables::Optimized),
        ] {
            let mut config = Config::new(quality.into(), subsampling);
            config.optimize = tables == HuffmanTables::Optimized;
            let encoder = Encoder::new(Quality::new(quality).unwrap_or_default()).huffman_tables(tables);
            let mut files = [Vec::new(), Vec::new()];
            let [theirs, ours_file] = &mut files;
            let times = time(&mut [
                &mut || *theirs = reference.encode(black_box(ours), width, height, &config),
                &mut || *ours_file = encoder.encode(black_box(ours), stride, width, height).expect("a file"),
            ]);
            assert!(theirs == ours_file, "{name}: the files are not the same");
            print(&format!("  save {quality} {tables:?}"), size, times);
        }
    }
}
