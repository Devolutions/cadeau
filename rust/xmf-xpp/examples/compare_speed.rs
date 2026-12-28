//! Times all functions on 1920x1200 images, against the C library if there is one.
//!
//! ```powershell
//! $env:XPP_REFERENCE_LIBRARY = 'C:\path\to\xppref.dll'
//! cargo run --release -p xmf-xpp --example compare_speed
//! ```
//!
//! With an argument, only the functions whose title contains it are timed. The versions take turns, so that other work on the computer slows them all equally.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.
#![allow(clippy::print_stdout)] // This is the output of the program.

#[path = "../tests/support/mod.rs"]
mod support;

use core::hint::black_box;
use core::num::NonZeroI16;
use core::ops::Range;
use std::env;
use std::time::Instant;

use support::reference::{Reference, LIBRARY_VARIABLE};
use support::{muts, planes, refs, Buffer, Case, Chroma, Direction, Noise};
use xmf_xpp::Size;

const SIZE: Size = Size {
    width: 1920,
    height: 1200,
};
const CASE: Case = Case {
    size: SIZE,
    padding: 0,
    packed: Direction::Down,
    planes: Direction::Down,
};
const ROUNDS: usize = 100;

/// Runs both versions once per round, and prints their fastest and median times.
///
/// Each one writes to its own buffers, given as `state`.
fn compare<S: Clone>(title: &str, state: &S, rust: impl Fn(&mut S), c: Option<impl Fn(&mut S)>) {
    if env::args().nth(1).is_some_and(|filter| !title.contains(&filter)) {
        return;
    }

    let (mut rust_state, mut c_state) = (state.clone(), state.clone());
    let (mut rust_times, mut c_times) = (Vec::new(), Vec::new());
    for _ in 0..ROUNDS {
        let start = Instant::now();
        rust(black_box(&mut rust_state));
        rust_times.push(start.elapsed().as_secs_f64() * 1000.0);
        if let Some(c) = &c {
            let start = Instant::now();
            c(black_box(&mut c_state));
            c_times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }

    rust_times.sort_by(f64::total_cmp);
    c_times.sort_by(f64::total_cmp);
    print!(
        "{title:<30} Rust min {:.3} median {:.3}",
        rust_times[0],
        rust_times[ROUNDS / 2]
    );
    if c_times.is_empty() {
        println!();
    } else {
        println!(
            "   C min {:.3} median {:.3}   ratio min {:.2} median {:.2}",
            c_times[0],
            c_times[ROUNDS / 2],
            rust_times[0] / c_times[0],
            rust_times[ROUNDS / 2] / c_times[ROUNDS / 2]
        );
    }
}

/// Returns a copy with changes in some columns, in pixels, of some rows.
fn changed(image: &Buffer<u8>, columns: Range<usize>, rows: impl IntoIterator<Item = usize>) -> Buffer<u8> {
    let mut other = image.clone();
    for y in rows {
        for byte in &mut other.data[y * SIZE.width * 4..][columns.start * 4..columns.end * 4] {
            *byte ^= 1;
        }
    }
    other
}

fn main() {
    let library = Reference::load();
    let library = library.as_ref();
    if library.is_none() {
        println!("No C library, set {LIBRARY_VARIABLE} to its path.");
    }
    println!("Times in ms per image of 1920x1200 pixels:");

    let noise = &mut Noise::new(1);
    let mut image = Buffer::<u8>::new(noise, SIZE.width * 4, SIZE.height, 0, Direction::Down);
    for alpha in image.data.iter_mut().skip(3).step_by(4) {
        *alpha = (*alpha).max(1); // C divides by it.
    }
    let src = image.plane();

    macro_rules! packed {
        ($title:literal, $rust:path, $c:expr) => {
            compare(
                $title,
                &image,
                |dst| $rust(src, &mut dst.plane_mut(), SIZE).expect("valid planes"),
                $c.map(|c| move |dst: &mut Buffer<u8>| c(src, &mut dst.plane_mut(), SIZE).expect("valid planes")),
            );
        };
    }
    packed!("copy", xmf_xpp::copy_rect, library.map(|c| c.copy("Xpp_Copy")));
    packed!(
        "multiply alpha",
        xmf_xpp::multiply_alpha,
        library.map(|c| c.packed("Xpp_MultiplyAlpha"))
    );
    packed!(
        "unmultiply alpha",
        xmf_xpp::unmultiply_alpha,
        library.map(|c| c.packed("Xpp_UnmultiplyAlpha"))
    );

    for (title, from, to) in [("move up", 8, 0), ("move down", 0, 8)] {
        let size = Size { height: 1192, ..SIZE };
        let (from, to) = (from * image.stride.unsigned_abs(), to * image.stride.unsigned_abs());
        let c = library.map(|c| c.move_rect("Xpp_Move"));
        compare(
            title,
            &image,
            |image| xmf_xpp::move_rect(&mut image.data, image.stride, from, to, size).expect("valid places"),
            c.map(|c| {
                move |image: &mut Buffer<u8>| c(&mut image.data, image.stride, from, to, size).expect("valid places")
            }),
        );
    }

    // Where the differences are decides how much of the images must be read. The other image is always
    // a copy, because comparing an image with itself reads half the memory.
    let all_rows = 0..SIZE.height;
    let comparisons = [
        ("equal", changed(&image, 0..0, 0..0)),
        ("first and last rows", changed(&image, 750..751, [0, 1199])),
        ("column 0", changed(&image, 0..1, all_rows.clone())),
        ("column 960", changed(&image, 960..961, all_rows.clone())),
        ("column 1919", changed(&image, 1919..1920, all_rows.clone())),
        ("columns 0 to 99", changed(&image, 0..100, all_rows.clone())),
        ("left half", changed(&image, 0..960, all_rows.clone())),
        ("800x600 window", changed(&image, 560..1360, 300..900)),
        ("everything", changed(&image, 0..1920, all_rows)),
    ];
    let bytes = Size {
        width: SIZE.width * 4,
        ..SIZE
    };
    for (title, other) in &comparisons {
        let c = library.map(|c| c.compare("Xpp_Compare32"));
        compare(
            &format!("compare32 {title}"),
            &None,
            |rect| *rect = xmf_xpp::compare32(src, other.plane(), SIZE).expect("valid planes"),
            c.map(|c| move |rect: &mut _| *rect = c(src, other.plane(), SIZE).expect("valid planes")),
        );
        let c = library.map(|c| c.compare("Xpp_Compare8"));
        compare(
            &format!("compare8 {title}"),
            &None,
            |rect| *rect = xmf_xpp::compare8(src, other.plane(), bytes).expect("valid planes"),
            c.map(|c| move |rect: &mut _| *rect = c(src, other.plane(), bytes).expect("valid planes")),
        );
    }

    macro_rules! planar {
        ($name:literal, $type:ty, $chroma:expr, $split:path, $c_split:literal, $join:path, $c_join:literal) => {
            let mut state = planes::<$type>(noise, CASE, $chroma);
            for plane in &mut state {
                plane.stride = plane.stride.min(1920); // Not used with padding.
            }
            let c = library.map(|c| c.split::<$type>($c_split));
            compare(
                concat!("BGRA to ", $name),
                &state,
                |dst| $split(src, &mut muts(dst).map(Buffer::plane_mut), SIZE).expect("valid planes"),
                c.map(|c| {
                    move |dst: &mut [Buffer<$type>; 3]| {
                        c(src, &mut muts(dst).map(Buffer::plane_mut), SIZE).expect("valid planes");
                    }
                }),
            );

            $split(src, &mut muts(&mut state).map(Buffer::plane_mut), SIZE).expect("valid planes");
            let from = refs(&state).map(Buffer::plane);
            let c = library.map(|c| c.join::<$type>($c_join));
            compare(
                concat!($name, " to BGRA"),
                &image,
                |dst| $join(from, &mut dst.plane_mut(), SIZE).expect("valid planes"),
                c.map(|c| move |dst: &mut Buffer<u8>| c(from, &mut dst.plane_mut(), SIZE).expect("valid planes")),
            );
        };
    }
    planar!(
        "YCoCg",
        i16,
        Chroma::Full,
        xmf_xpp::bgra_to_ycocg,
        "Xpp_RGBToYCoCgR_16s_P3AC4R",
        xmf_xpp::ycocg_to_bgra,
        "Xpp_YCoCgRToRGB_16s_P3AC4R"
    );
    planar!(
        "YCoCg420",
        u8,
        Chroma::Half,
        xmf_xpp::bgra_to_ycocg420,
        "Xpp_RGBToYCoCgR420_8u_P3AC4R",
        xmf_xpp::ycocg420_to_bgra,
        "Xpp_YCoCgR420ToRGB_8u_P3AC4R"
    );
    planar!(
        "A710",
        i16,
        Chroma::Full,
        xmf_xpp::bgra_to_a710,
        "Xpp_RGBToA710_16s_P3AC4R",
        xmf_xpp::a710_to_bgra,
        "Xpp_A710ToRGB_16s_P3AC4R"
    );

    let words = noise.words(SIZE.width * SIZE.height * 2);
    let c = library.map(|c| c.math("Xpp_MulC_16s_I"));
    compare(
        "multiply 4.6M words",
        &words,
        |values| xmf_xpp::mul_c(values, 3),
        c.map(|c| move |values: &mut Vec<i16>| c(values, 3)),
    );
    let divisor = NonZeroI16::new(3).expect("not zero");
    let c = library.map(|c| c.math("Xpp_DivC_16s_I"));
    compare(
        "divide 4.6M words",
        &words,
        |values| xmf_xpp::div_c(values, divisor),
        c.map(|c| move |values: &mut Vec<i16>| c(values, 3)),
    );
}
