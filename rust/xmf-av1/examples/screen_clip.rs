//! Writes a clip of a made-up screen as raw I420 pictures, to measure encoders.
//!
//! `cargo run --release --example screen_clip -- scrolling 1920 1200 100 scrolling.yuv`

// A tool for developers: its input is trusted.
#![allow(
    unreachable_pub,
    unused_crate_dependencies,
    clippy::cast_lossless,
    clippy::cast_possible_truncation
)]
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::similar_names
)]

use std::fs::File;
use std::io::{BufWriter, Write};

#[path = "../tests/screen/mod.rs"]
mod screen;

use screen::{Scene, Screen};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [scene, width, height, count, path] = args.as_slice() else {
        let names = Scene::ALL.map(Scene::name).join(", ");
        return Err(
            format!("usage: screen_clip <scene> <width> <height> <frames> <file>, with one of: {names}").into(),
        );
    };
    let scene = Scene::ALL
        .into_iter()
        .find(|other| other.name() == scene)
        .ok_or("unknown scene")?;
    let mut screen = Screen::new(scene, width.parse()?, height.parse()?);
    let mut file = BufWriter::new(File::create(path)?);
    for _ in 0..count.parse()? {
        file.write_all(&screen.next_frame())?;
    }
    file.flush()?;
    Ok(())
}
