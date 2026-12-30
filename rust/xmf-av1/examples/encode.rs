//! Encodes a clip of raw I420 pictures with one of our encoders, and prints the time of each frame. `tools/measure.py`
//! uses it.
//!
//! `cargo run --release --example encode -- av1 clip.yuv 1920 1200 10 1000 out.ivf`
//!
//! A last argument is the file for the decoded pictures, as our decoder makes them.
//!
//! The names are `av1`, and `av1-` with a number of threads.

// A tool for developers: its input is trusted.
#![allow(
    unused_crate_dependencies,
    clippy::cast_possible_truncation,
    clippy::print_stdout,
    clippy::unwrap_used
)]

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::time::{Duration, Instant};

use xmf_av1::{Decoder, Encoder, EncoderConfig, Image, ImagePlane};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [name, clip, width, height, rate, kbps, path, decoded_path @ ..] = args.as_slice() else {
        return Err("usage: encode av1 <clip> <width> <height> <rate> <kbit/s> <out.ivf> [<decoded.yuv>]".into());
    };
    let threads = name
        .strip_prefix("av1")
        .ok_or("unknown encoder")?
        .trim_start_matches('-');
    let (width, height, rate): (u32, u32, u32) = (width.parse()?, height.parse()?, rate.parse()?);
    let mut config = EncoderConfig::new(width, height);
    config.bitrate = kbps.parse()?;
    if !threads.is_empty() {
        config.threads = threads.parse()?;
    }
    let mut encoder = Encoder::new(config)?;

    let luma = (width * height) as usize;
    let stride = width.div_ceil(2) as usize;
    let chroma = stride * height.div_ceil(2) as usize;
    let mut data = vec![0; luma + 2 * chroma];
    let mut clip = File::open(clip)?;
    let mut packets = Vec::new();
    while clip.read_exact(&mut data).is_ok() {
        let (y, uv) = data.split_at(luma);
        let (u, v) = uv.split_at(chroma);
        let planes = [(y, width as usize), (u, stride), (v, stride)].map(|(data, stride)| ImagePlane { data, stride });
        let image = Image::new(width, height, planes)?;
        let time = Duration::from_secs(1) * packets.len() as u32 / rate;
        let start = Instant::now();
        let packet = encoder.encode(&image, time, false)?;
        println!(
            "frame {:.3} ms {} bytes",
            start.elapsed().as_secs_f64() * 1000.0,
            packet.data.len()
        );
        packets.push(packet.data);
    }

    if let [path] = decoded_path {
        write_decoded(path, &packets)?;
    }

    let mut out = Vec::from(*b"DKIF\0\0\x20\0AV01");
    out.extend((width as u16).to_le_bytes());
    out.extend((height as u16).to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out.extend((packets.len() as u32).to_le_bytes());
    out.extend([0; 4]);
    for (time, packet) in (0u64..).zip(packets) {
        // Some readers of IVF files need the temporal delimiter.
        const DELIMITER: [u8; 2] = [0x12, 0];
        out.extend((packet.len() as u32 + 2).to_le_bytes());
        out.extend(time.to_le_bytes());
        out.extend(DELIMITER);
        out.extend(packet);
    }
    File::create(path)?.write_all(&out)?;
    Ok(())
}

fn write_decoded(path: &str, packets: &[Vec<u8>]) -> Result<(), Box<dyn std::error::Error>> {
    let mut file = BufWriter::new(File::create(path)?);
    let mut decoder = Decoder::default();
    for packet in packets {
        decoder.decode(packet)?;
        let frame = decoder.next_frame().ok_or("a packet has no frame")?;
        for plane in frame.planes() {
            plane.rows().try_for_each(|row| file.write_all(row))?;
        }
    }
    Ok(file.flush()?)
}
