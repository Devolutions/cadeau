//! Times the conversions on a 1920x1200 frame, on one thread, against the reference DLL if there is one.
//!
//! ```powershell
//! $env:XMF_REFERENCE_LIBRARY = 'C:\path\to\xmf.dll'
//! cargo run --release -p xmf-color --example color_speed
//! ```
//!
//! The versions take turns, so that other work on the computer slows them all equally.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.
#![allow(clippy::print_stdout)] // This is the output of the program.

#[path = "../tests/support/mod.rs"]
mod support;

use std::hint::black_box;
use std::time::Instant;

use support::{noise, Image, Reference};
use xmf_color::{
    avc444_to_bgra, bgra_to_avc444, bgra_to_yuv420, bgra_to_yuv444, scalar, yuv420_to_bgra, yuv444_to_bgra, Avc444,
    Avc444Layout, Avc444Mut, ChromaFilter, Plane, PlaneMut, Rect, Size, Threads, Yuv444, Yuv444Mut,
};

const SIZE: Size = Size {
    width: 1920,
    height: 1200,
};
const STRIDE: usize = 1920 * 4;
const ROUNDS: usize = 200;

/// The name of a version and a closure that converts one frame.
type Version<'a> = (&'a str, Box<dyn FnMut() + 'a>);

/// Runs each version once per round, and prints its fastest, median and 90th percentile times.
fn compare(title: &str, versions: &mut [Version<'_>]) {
    let mut times = vec![Vec::with_capacity(ROUNDS); versions.len()];
    for _ in 0..ROUNDS {
        for ((_, convert), times) in versions.iter_mut().zip(&mut times) {
            let start = Instant::now();
            convert();
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }

    println!("{title}, ms per frame:");
    for ((name, _), mut times) in versions.iter().zip(times) {
        times.sort_by(f64::total_cmp);
        println!(
            "  {name:<8} min {:.2}  median {:.2}  p90 {:.2}",
            times[0],
            times[ROUNDS / 2],
            times[ROUNDS * 9 / 10]
        );
    }
}

fn main() {
    let reference = Reference::load();
    if reference.is_none() {
        println!("No reference DLL found, set {} to its path.", support::DLL_VARIABLE);
    }

    let bgra = noise(1, STRIDE * SIZE.height);
    let src = Plane {
        data: &bgra,
        stride: STRIDE,
    };
    let mut images = [(); 3].map(|()| Image::new(SIZE, 0, 0));
    let [for_c, for_scalar, for_simd] = &mut images;

    let mut versions: Vec<Version<'_>> = Vec::new();
    if let Some(reference) = &reference {
        let convert = || reference.bgra_to_yuv420(black_box(src), black_box(for_c), SIZE);
        versions.push(("DLL", Box::new(convert)));
    }
    versions.push((
        "scalar",
        Box::new(|| {
            scalar::bgra_to_yuv420(black_box(src), black_box(&mut for_scalar.as_yuv_mut()), SIZE)
                .expect("valid planes");
        }),
    ));
    versions.push((
        "fast",
        Box::new(|| {
            bgra_to_yuv420(black_box(src), black_box(&mut for_simd.as_yuv_mut()), SIZE).expect("valid planes");
        }),
    ));
    compare("BGRA to YCbCr", &mut versions);
    drop(versions);

    let yuv = &images[2];
    let mut frames = [(); 3].map(|()| vec![0; STRIDE * SIZE.height]);
    let [for_c, for_scalar, for_simd] = &mut frames;
    let as_plane = |data| PlaneMut { data, stride: STRIDE };
    let (mut for_c, mut for_scalar, mut for_simd) = (as_plane(for_c), as_plane(for_scalar), as_plane(for_simd));

    let mut versions: Vec<Version<'_>> = Vec::new();
    if let Some(reference) = &reference {
        let convert = || reference.yuv420_to_bgra(black_box(yuv), black_box(&mut for_c), SIZE);
        versions.push(("DLL", Box::new(convert)));
    }
    versions.push((
        "scalar",
        Box::new(|| {
            scalar::yuv420_to_bgra(black_box(yuv.as_yuv()), black_box(&mut for_scalar), SIZE).expect("valid planes");
        }),
    ));
    versions.push((
        "fast",
        Box::new(|| {
            yuv420_to_bgra(black_box(yuv.as_yuv()), black_box(&mut for_simd), SIZE).expect("valid planes");
        }),
    ));
    compare("YCbCr to BGRA", &mut versions);

    compare_yuv444(src);
    for layout in [Avc444Layout::V1, Avc444Layout::V2] {
        compare_avc444(src, layout);
    }
}

fn compare_yuv444(src: Plane<'_>) {
    const WIDTH: usize = SIZE.width;
    let mut planes = [(); 6].map(|()| vec![0; WIDTH * SIZE.height]);
    let [y0, u0, v0, y1, u1, v1] = &mut planes;
    let [y0, u0, v0, y1, u1, v1] = [y0, u0, v0, y1, u1, v1].map(|data| PlaneMut { data, stride: WIDTH });
    let mut for_scalar = Yuv444Mut { y: y0, u: u0, v: v0 };
    let mut for_simd = Yuv444Mut { y: y1, u: u1, v: v1 };
    let mut versions: Vec<Version<'_>> = vec![
        (
            "scalar",
            Box::new(|| {
                scalar::bgra_to_yuv444(black_box(src), black_box(&mut for_scalar), SIZE).expect("valid planes");
            }),
        ),
        (
            "fast",
            Box::new(|| bgra_to_yuv444(black_box(src), black_box(&mut for_simd), SIZE).expect("valid planes")),
        ),
    ];
    compare("BGRA to YCbCr 4:4:4", &mut versions);
    drop(versions);

    let [y, u, v] = [0, 1, 2].map(|i| Plane {
        data: &planes[i],
        stride: WIDTH,
    });
    let yuv = Yuv444 { y, u, v };
    let mut frames = [(); 2].map(|()| vec![0; STRIDE * SIZE.height]);
    let [for_scalar, for_simd] = &mut frames;
    let [mut for_scalar, mut for_simd] = [for_scalar, for_simd].map(|data| PlaneMut { data, stride: STRIDE });
    let mut versions: Vec<Version<'_>> = vec![
        (
            "scalar",
            Box::new(|| {
                scalar::yuv444_to_bgra(black_box(yuv), black_box(&mut for_scalar), SIZE).expect("valid planes");
            }),
        ),
        (
            "fast",
            Box::new(|| yuv444_to_bgra(black_box(yuv), black_box(&mut for_simd), SIZE).expect("valid planes")),
        ),
    ];
    compare("YCbCr 4:4:4 to BGRA", &mut versions);
}

fn compare_avc444(src: Plane<'_>, layout: Avc444Layout) {
    let mut views = [(); 4].map(|()| Image::new(SIZE, 0, 0));
    let whole = [Rect::whole(SIZE)];
    let [main, auxiliary, fast_main, fast_auxiliary] = &mut views;
    let view = |main, auxiliary| Avc444Mut {
        main: Some(Image::as_yuv_mut(main)),
        auxiliary: Some(Image::as_yuv_mut(auxiliary)),
        size: SIZE,
        layout,
    };
    let (mut for_scalar, mut for_simd) = (view(main, auxiliary), view(fast_main, fast_auxiliary));
    let mut versions: Vec<Version<'_>> = vec![
        (
            "scalar",
            Box::new(|| scalar::bgra_to_avc444(black_box(src), SIZE, &mut for_scalar).expect("valid planes")),
        ),
        (
            "fast",
            Box::new(|| {
                bgra_to_avc444(black_box(src), SIZE, &mut for_simd, &whole, Threads::NONE).expect("valid planes");
            }),
        ),
    ];
    compare(&format!("BGRA to AVC444 {layout:?}"), &mut versions);
    drop(versions);

    let src = Avc444 {
        main: views[0].as_yuv(),
        auxiliary: views[1].as_yuv(),
        size: SIZE,
        layout,
    };
    let filter = ChromaFilter::default();
    let mut frames = [(); 2].map(|()| vec![0; STRIDE * SIZE.height]);
    let [for_scalar, for_simd] = &mut frames;
    let [mut for_scalar, mut for_simd] = [for_scalar, for_simd].map(|data| PlaneMut { data, stride: STRIDE });
    let mut versions: Vec<Version<'_>> = vec![
        (
            "scalar",
            Box::new(|| scalar::avc444_to_bgra(black_box(&src), filter, &mut for_scalar, SIZE).expect("valid planes")),
        ),
        (
            "fast",
            Box::new(|| {
                avc444_to_bgra(black_box(&src), filter, &mut for_simd, SIZE, &whole, Threads::NONE)
                    .expect("valid planes");
            }),
        ),
    ];
    compare(&format!("AVC444 {layout:?} to BGRA"), &mut versions);
}
