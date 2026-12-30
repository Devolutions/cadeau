//! Encodes the video of a WebM file again, and copies the rest: other tracks, chapters and tags.

#![allow(unused_crate_dependencies)]
#![allow(clippy::print_stdout)]

use std::path::Path;
use std::{env, io};

use cadeau::xmf::vpx::{VpxCodec, VpxDecoder, VpxEncoder};
use cadeau::xmf::webm::{WebmCodec, WebmFrame, WebmReader, WebmTrackKind, WebmWriter};

const USAGE: &str = "--in <PATH> --out <PATH> [--codec <vp8|vp9>] [--bitrate <KBPS>] [--lib-xmf <PATH>]";

const FRAME_IS_KEY: u32 = 1;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let args = parse_args(&args)?;
    let (Some(input), Some(output)) = (args.input, args.output) else {
        println!("Usage: convert {USAGE}");
        return Ok(());
    };

    // SAFETY: No initialisation or termination routine in the XMF library we should worry about for preconditions.
    #[cfg(feature = "dlopen")]
    unsafe {
        cadeau::xmf::init(args.lib_xmf_path)?;
    }

    let mut reader = WebmReader::open(input)?;
    let mut writer = WebmWriter::to_file(output)?;
    writer.set_cues_room(65536)?;

    let mut video = None;
    for (index, track) in reader.tracks().iter().enumerate() {
        let mut track = track.clone();
        if let (WebmTrackKind::Video { width, height, .. }, None) = (&track.kind, &video) {
            let source = match track.codec {
                WebmCodec::Vp8 => VpxCodec::VP8,
                WebmCodec::Vp9 => VpxCodec::VP9,
                codec => return Err(format!("unsupported codec: {codec:?}").into()),
            };
            let decoder = VpxDecoder::builder().codec(source).threads(4).build()?;
            let encoder = VpxEncoder::builder()
                .codec(args.codec)
                .width(*width)
                .height(*height)
                .bitrate(args.bitrate)
                .timebase_num(1)
                .timebase_den(1000)
                .threads(4)
                .build()?;
            video = Some((index, decoder, encoder));
            track.codec = match args.codec {
                VpxCodec::VP8 => WebmCodec::Vp8,
                VpxCodec::VP9 => WebmCodec::Vp9,
            };
            // The writer makes the one of VP9 from the first frame.
            track.codec_private.clear();
        }
        writer.add_track(&track)?;
    }
    for tag in reader.tags()? {
        writer.add_tag(&tag)?;
    }
    for chapter in reader.chapters()? {
        writer.add_chapter(&chapter)?;
    }
    let (video, mut decoder, mut encoder) = video.ok_or("no video track")?;

    let mut count = 0;
    while let Some(frame) = reader.next_frame()? {
        if frame.track != video {
            writer.write_frame(&frame)?;
            continue;
        }
        decoder.decode(frame.data)?;
        let image = decoder.next_frame()?;
        encoder.encode_frame(&image, i64::try_from(frame.time.as_millis())?, 100, 0)?;
        for encoded in encoder.packet_iterator().filter_map(|packet| packet.frame()) {
            let data = encoded.buffer().ok_or("no data in the packet")?;
            let is_keyframe = encoded.flags() & FRAME_IS_KEY != 0;
            writer.write_frame(&WebmFrame::new(video, frame.time, &data).with_keyframe(is_keyframe))?;
            count += 1;
        }
    }
    writer.finish()?;
    println!("Converted {count} frames into {}", output.display());
    Ok(())
}

struct Args<'a> {
    input: Option<&'a Path>,
    output: Option<&'a Path>,
    codec: VpxCodec,
    bitrate: u32,
    #[cfg_attr(not(feature = "dlopen"), allow(dead_code))]
    lib_xmf_path: &'a str,
}

fn parse_args<'a>(mut input: &[&'a str]) -> io::Result<Args<'a>> {
    let mut args = Args {
        input: None,
        output: None,
        codec: VpxCodec::VP9,
        bitrate: 2000,
        lib_xmf_path: "./libxmf.so",
    };
    loop {
        input = match input {
            ["--in", value, rest @ ..] => {
                args.input = Some(Path::new(*value));
                rest
            }
            ["--out", value, rest @ ..] => {
                args.output = Some(Path::new(*value));
                rest
            }
            ["--codec", "vp8", rest @ ..] => {
                args.codec = VpxCodec::VP8;
                rest
            }
            ["--codec", "vp9", rest @ ..] => {
                args.codec = VpxCodec::VP9;
                rest
            }
            ["--bitrate", value, rest @ ..] => {
                args.bitrate = value.parse().map_err(io::Error::other)?;
                rest
            }
            ["--lib-xmf", value, rest @ ..] => {
                args.lib_xmf_path = value;
                rest
            }
            [] => return Ok(args),
            [unexpected, ..] => return Err(io::Error::other(format!("unexpected argument: {unexpected}"))),
        };
    }
}
