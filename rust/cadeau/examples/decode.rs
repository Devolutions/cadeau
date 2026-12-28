//! Decodes a WebM file recorded by XMF into one image per video frame, plus a `frame_meta.psv` file.
//!
//! The output folder has the same layout as the capture folder read by the `transcode` example.

#![allow(unused_crate_dependencies)]
#![allow(clippy::print_stdout)]
#![allow(clippy::unwrap_used)]

use std::ffi::CString;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write as _};
use std::path::Path;
use std::{env, io};

use cadeau::xmf::vpx::{VpxCodec, VpxDecoder, VpxImage};
use webm_iterable::matroska_spec::{Block, Master, MatroskaSpec, SimpleBlock};
use webm_iterable::WebmIterator;

const USAGE: &str = "--in <PATH> --out <FOLDER> [--format <png|bmp>] [--lib-xmf <PATH>]";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let args: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let args = parse_args(&args)?;

    if args.show_usage {
        let prgm_name = env::args().next().unwrap();
        println!("Usage: {prgm_name} {USAGE}");
        return Ok(());
    } else {
        println!("{args:?}");
    }

    let input_path = args.input_path.ok_or("--in argument is required")?;
    let output_path = args.output_path.ok_or("--out argument is required")?;

    // SAFETY: No initialisation or termination routine in the XMF library we should worry about for preconditions.
    #[cfg(feature = "dlopen")]
    unsafe {
        cadeau::xmf::init(args.lib_xmf_path)?;
    }

    assert!(cadeau::xmf::is_init());

    fs::create_dir_all(output_path)?;
    let mut psv = BufWriter::new(File::create(output_path.join("frame_meta.psv"))?);
    writeln!(psv, "FrameTime|FrameSize|FrameFile")?;

    let input = BufReader::new(File::open(input_path)?);
    let block_group = MatroskaSpec::BlockGroup(Master::Start);

    let mut codec = None;
    let mut decoder = None;
    let mut timestamp_scale = 1_000_000; // Nanoseconds per timestamp unit
    let mut cluster_timestamp = 0;
    let mut frame_count = 0;

    for tag in WebmIterator::new(input, &[block_group]) {
        let (block_timestamp, data) = match tag? {
            MatroskaSpec::TimestampScale(scale) => {
                timestamp_scale = scale;
                continue;
            }
            MatroskaSpec::CodecID(id) => {
                codec = match id.as_str() {
                    "V_VP8" => Some(VpxCodec::VP8),
                    "V_VP9" => Some(VpxCodec::VP9),
                    _ => return Err(format!("unsupported codec: {id}").into()),
                };
                continue;
            }
            MatroskaSpec::Timestamp(timestamp) => {
                cluster_timestamp = timestamp;
                continue;
            }
            MatroskaSpec::SimpleBlock(data) => {
                let block = SimpleBlock::try_from(&data)?;
                (block.timestamp, block.raw_frame_data().to_vec())
            }
            MatroskaSpec::BlockGroup(Master::Full(children)) => {
                let data = children
                    .iter()
                    .find_map(|child| match child {
                        MatroskaSpec::Block(data) => Some(data),
                        _ => None,
                    })
                    .ok_or("no block in block group")?;
                let block = Block::try_from(data)?;
                (block.timestamp, block.raw_frame_data().to_vec())
            }
            _ => continue,
        };

        if decoder.is_none() {
            let codec = codec.take().ok_or("no codec found before the first frame")?;
            decoder = Some(VpxDecoder::builder().codec(codec).threads(4).build()?);
        }
        let decoder = decoder.as_mut().unwrap();

        decoder.decode(&data)?;
        let image = decoder.next_frame()?;
        let (width, height) = (image.width(), image.height());

        let timestamp = cluster_timestamp
            .checked_add_signed(i64::from(block_timestamp))
            .ok_or("invalid block timestamp")?;
        let frame_time = timestamp * timestamp_scale / 1_000_000;

        let frame_file = format!("frame_{frame_count:04}.{}", args.format);
        save_image(&output_path.join(&frame_file), &to_bgra(&image)?, width, height)?;
        writeln!(psv, "{frame_time}|{width}x{height}|{frame_file}")?;

        println!("image: {width}x{height}, time: {frame_time}");
        frame_count += 1;
    }

    psv.flush()?;

    println!("Decoded {frame_count} frames into {}", output_path.display());

    Ok(())
}

/// Converts to BGRA, assuming the full range BT.709 colors that the XMF recorder writes.
///
/// The decoder cannot tell: VP8 streams are always reported as studio range.
fn to_bgra(image: &VpxImage<'_>) -> Result<Vec<u8>, &'static str> {
    let planes = image.i420_planes().ok_or("only 8-bit I420 images are supported")?;

    let mut bgra = Vec::with_capacity(planes.y.width() * planes.y.height() * 4);

    // Each chroma row covers two luma rows.
    let chroma_rows = planes.u.rows().zip(planes.v.rows()).flat_map(|row| [row, row]);

    for (y_row, (u_row, v_row)) in planes.y.rows().zip(chroma_rows) {
        for (x, &y) in y_row.iter().enumerate() {
            let y = i32::from(y) << 8;
            let u = i32::from(u_row[x / 2]) - 128;
            let v = i32::from(v_row[x / 2]) - 128;

            // Same coefficients as Xpp_YCbCr420ToRGB_8u_P3AC4R.
            let b = to_u8((y + 475 * u) >> 8);
            let g = to_u8((y - 48 * u - 120 * v) >> 8);
            let r = to_u8((y + 403 * v) >> 8);

            bgra.extend_from_slice(&[b, g, r, 0xFF]);
        }
    }

    Ok(bgra)
}

fn to_u8(value: i32) -> u8 {
    u8::try_from(value.clamp(0, 255)).unwrap()
}

fn save_image(path: &Path, bgra: &[u8], width: u32, height: u32) -> Result<(), Box<dyn std::error::Error>> {
    let c_path = CString::new(path.to_str().ok_or("output path is not valid UTF-8")?)?;
    let step = width * 4;

    assert_eq!(bgra.len(), usize::try_from(step)? * usize::try_from(height)?);

    // SAFETY: The path is a valid C string, and the buffer holds `height` rows of `step` bytes as asserted above.
    let saved = unsafe { xmf_sys::XmfImage_SaveFile(c_path.as_ptr(), bgra.as_ptr(), width, height, step) };

    if saved {
        Ok(())
    } else {
        Err(format!("failed to save {}", path.display()).into())
    }
}

#[derive(Debug)]
struct Args<'a> {
    input_path: Option<&'a Path>,
    output_path: Option<&'a Path>,
    format: &'a str,
    #[cfg_attr(not(feature = "dlopen"), allow(dead_code))]
    lib_xmf_path: &'a str,
    show_usage: bool,
}

fn parse_args<'a>(mut input: &[&'a str]) -> io::Result<Args<'a>> {
    let mut args = Args {
        input_path: None,
        output_path: None,
        format: "png",
        lib_xmf_path: "./libxmf.so",
        show_usage: false,
    };

    loop {
        match input {
            ["--lib-xmf", value, rest @ ..] => {
                args.lib_xmf_path = value;
                input = rest;
            }
            ["--input" | "--in" | "-i", value, rest @ ..] => {
                args.input_path = Some(Path::new(*value));
                input = rest;
            }
            ["--output" | "--out" | "-o", value, rest @ ..] => {
                args.output_path = Some(Path::new(*value));
                input = rest;
            }
            ["--format", value @ ("png" | "bmp"), rest @ ..] => {
                args.format = value;
                input = rest;
            }
            ["--help" | "-h", rest @ ..] => {
                args.show_usage = true;
                input = rest;
            }
            [unexpected_arg, ..] => {
                return Err(io::Error::other(format!("unexpected argument: {unexpected_arg}")));
            }
            [] => break,
        }
    }

    Ok(args)
}
