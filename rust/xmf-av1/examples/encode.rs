//! Encodes a clip of raw I420 pictures with one of our encoders, and prints the time of each frame. `tools/measure.py`
//! uses it.
//!
//! `cargo run --release --example encode -- av1 clip.yuv 1920 1200 10 1000 out.ivf`
//!
//! A last argument is the file for the decoded pictures, as our decoder makes them.
//!
//! The names are `av1`, `av1-` with a number of threads, `av1-q` with the largest quantizer, and `vp9-4`, `vp9-6` and
//! `vp9-9` for our VP9 encoder at each of its speeds. `picture-` with a quality from 0 to 100 encodes each frame as a
//! single picture, in limited range like the clips.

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

use xmf_av1::{encode_picture, Decoder, Encoder, EncoderConfig, Image, ImagePlane, PictureConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [name, clip, width, height, rate, kbps, path, decoded_path @ ..] = args.as_slice() else {
        return Err("usage: encode av1 <clip> <width> <height> <rate> <kbit/s> <out.ivf> [<decoded.yuv>]".into());
    };
    let (width, height, rate): (u32, u32, u32) = (width.parse()?, height.parse()?, rate.parse()?);
    let mut encoder = AnyEncoder::new(name, (width, height), rate, kbps.parse()?)?;

    let luma = (width * height) as usize;
    let stride = width.div_ceil(2) as usize;
    let chroma = stride * height.div_ceil(2) as usize;
    let mut data = vec![0; luma + 2 * chroma];
    let mut clip = File::open(clip)?;
    let mut packets = Vec::new();
    while clip.read_exact(&mut data).is_ok() {
        let (y, uv) = data.split_at(luma);
        let (u, v) = uv.split_at(chroma);
        let planes = [(y, width as usize), (u, stride), (v, stride)];
        let start = Instant::now();
        let packet = encoder.encode((width, height), planes, packets.len() as u32)?;
        println!(
            "frame {:.3} ms {} bytes",
            start.elapsed().as_secs_f64() * 1000.0,
            packet.len()
        );
        packets.push(packet);
    }

    if let [path] = decoded_path {
        write_decoded(path, &packets)?;
    }

    let is_av1 = !matches!(encoder, AnyEncoder::Vp9(..));
    let mut out = Vec::from(*b"DKIF\0\0\x20\0");
    out.extend(if is_av1 { b"AV01" } else { b"VP90" });
    out.extend((width as u16).to_le_bytes());
    out.extend((height as u16).to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out.extend((packets.len() as u32).to_le_bytes());
    out.extend([0; 4]);
    for (time, packet) in (0u64..).zip(packets) {
        // Some readers of IVF files need the temporal delimiter of AV1.
        let delimiter: &[u8] = if is_av1 { &[0x12, 0] } else { &[] };
        out.extend(((packet.len() + delimiter.len()) as u32).to_le_bytes());
        out.extend(time.to_le_bytes());
        out.extend(delimiter);
        out.extend(packet);
    }
    File::create(path)?.write_all(&out)?;
    Ok(())
}

/// One of our encoders, with the number of frames in a second.
enum AnyEncoder {
    Av1(Box<Encoder>, u32),
    Picture(PictureConfig),
    Vp9(Box<xmf_vp9::Encoder>),
}

impl AnyEncoder {
    fn new(name: &str, (width, height): (u32, u32), rate: u32, kbps: u32) -> Result<Self, Box<dyn std::error::Error>> {
        if let Some(speed) = name.strip_prefix("vp9-") {
            let mut config = xmf_vp9::EncoderConfig::new(width, height);
            config.speed = match speed {
                "4" => xmf_vp9::Speed::Four,
                "6" => xmf_vp9::Speed::Six,
                "9" => xmf_vp9::Speed::Nine,
                _ => return Err("unknown speed".into()),
            };
            config.timebase.denominator = rate;
            config.bitrate = kbps;
            return Ok(Self::Vp9(Box::new(xmf_vp9::Encoder::new(config)?)));
        }
        if let Some(quality) = name.strip_prefix("picture-") {
            let mut config = PictureConfig::new(quality.parse()?);
            config.is_full_range = false;
            return Ok(Self::Picture(config));
        }
        let threads = name.strip_prefix("av1").ok_or("unknown encoder")?;
        let mut config = EncoderConfig::new(width, height);
        config.bitrate = kbps;
        if let Some(quantizer) = threads.strip_prefix("-q") {
            config.max_quantizer = quantizer.parse()?;
        } else if let Some(threads) = threads.strip_prefix('-') {
            config.threads = threads.parse()?;
        }
        Ok(Self::Av1(Box::new(Encoder::new(config)?), rate))
    }

    /// Encodes the next picture, from the data and the strides of its planes.
    fn encode(
        &mut self,
        (width, height): (u32, u32),
        planes: [(&[u8], usize); 3],
        index: u32,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        match self {
            Self::Av1(encoder, rate) => {
                let planes = planes.map(|(data, stride)| ImagePlane { data, stride });
                let time = Duration::from_secs(1) * index / *rate;
                let packet = encoder.encode(&Image::new(width, height, planes)?, time, false)?;
                Ok(packet.data)
            }
            Self::Picture(config) => {
                let planes = planes.map(|(data, stride)| ImagePlane { data, stride });
                Ok(encode_picture(&Image::new(width, height, planes)?, config)?)
            }
            Self::Vp9(encoder) => {
                let planes = planes.map(|(data, stride)| xmf_vp9::ImagePlane { data, stride });
                let image = xmf_vp9::Image::new(width, height, planes)?;
                let packet = encoder.encode(&image, index.into(), 1, xmf_vp9::FrameFlags::default())?;
                Ok(packet.ok_or("a frame was dropped")?.data.to_vec())
            }
        }
    }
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
