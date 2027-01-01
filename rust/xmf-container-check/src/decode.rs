//! Decodes files with FFmpeg and with `xmf-media`, to compare the pictures and the sound.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::process::{Command, Output};

use xmf_color::ChromaFormat;
use xmf_media::{AudioCodec, AudioDecoder, Picture, VideoDecoder, VideoFile};
use xmf_mp4::Recording;
use xmf_webm::TrackSettings;

use crate::movie::Data;
use crate::Failure;

/// Decoded picture.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Shown {
    /// When it is shown.
    pub(crate) time_ns: i64,
    /// Size and checksum of its three planes.
    pub(crate) data: Data,
    /// Width and height. FFmpeg does not give them.
    pub(crate) size: (usize, usize),
    /// Brightness of the pixels. FFmpeg does not give it.
    pub(crate) luma: Vec<u8>,
}

/// Returns `None` for a format that is not known.
fn shown(picture: &Picture<'_>) -> Option<Shown> {
    let (width, height) = (picture.width as usize, picture.height as usize);
    let chroma = match picture.chroma {
        ChromaFormat::I420 => (width.div_ceil(2), height.div_ceil(2)),
        ChromaFormat::I422 => (width.div_ceil(2), height),
        ChromaFormat::I444 => (width, height),
        _ => (0, 0),
    };
    let sample_len = usize::from(picture.bit_depth.div_ceil(8));
    let mut bytes = Vec::new();
    for (plane, (width, height)) in picture.planes.iter().zip([(width, height), chroma, chroma]) {
        for row in 0..height {
            let start = row * plane.stride;
            bytes.extend(plane.data.get(start..start + width * sample_len)?);
        }
    }
    let data = Data::new(&bytes);
    bytes.truncate(width * height * sample_len);
    if sample_len == 2 {
        // Only 8 bits are used to tell how good a picture is.
        let samples = bytes
            .chunks_exact(2)
            .map(|sample| u16::from_ne_bytes([sample[0], sample[1]]));
        bytes = samples
            .map(|sample| (sample >> (picture.bit_depth - 8)).to_le_bytes()[0])
            .collect();
    }
    Some(Shown {
        time_ns: i64::try_from(picture.time_ns).unwrap_or(i64::MAX),
        data,
        size: (width, height),
        luma: bytes,
    })
}

/// Decodes the pictures of a file with `xmf-media`. Returns `None` when it does not support the codec.
pub(crate) fn our_pictures(path: &Path) -> Result<Option<Vec<Shown>>, Failure> {
    let opened = match crate::protect::key_id_of(path)? {
        Some(id) => VideoFile::open_with_cipher(path, crate::protect::cipher(&id).ok_or("unknown key")?),
        None => VideoFile::open(path),
    };
    let mut file = match opened {
        Err(xmf_media::Error::UnsupportedCodec | xmf_media::Error::NoVideo) => return Ok(None),
        result => result?,
    };
    let mut decoder = VideoDecoder::new(file.track().codec, 1);
    let mut pictures = Vec::new();
    while let Some(packet) = file.next_packet()? {
        decoder.decode(packet.data, packet.time_ns)?;
        while let Some(picture) = decoder.next_picture() {
            pictures.push(shown(&picture).ok_or("a plane is too small")?);
        }
    }
    decoder.flush();
    while let Some(picture) = decoder.next_picture() {
        pictures.push(shown(&picture).ok_or("a plane is too small")?);
    }
    Ok(Some(pictures))
}

fn start(path: &Path, decoder: &[&str], args: &[&str]) -> Result<Output, Failure> {
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-nostdin", "-v", "warning", "-copyts"]);
    Ok(command.args(decoder).arg("-i").arg(path).args(args).output()?)
}

/// Decodes the pictures of the first video with FFmpeg. Also returns its messages.
pub(crate) fn ffmpeg_pictures(path: &Path) -> Result<(Vec<Shown>, String), Failure> {
    let args = [
        "-map",
        "0:v:0?",
        "-fps_mode",
        "passthrough",
        "-noautoscale",
        "-enc_time_base",
        "1:1000000",
        "-f",
        "framehash",
        "-hash",
        "adler32",
        "-",
    ];
    let output = start(path, &[], &args)?;
    let mut pictures = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let values: Vec<&str> = line.split(',').map(str::trim).collect();
        // Track, time of decoding, time, duration, size and checksum.
        if let ["0", _, time, _, size, hash] = values[..] {
            pictures.push(Shown {
                time_ns: time.parse::<i64>()? * 1000,
                data: Data {
                    size: size.parse()?,
                    hash: u32::from_str_radix(hash, 16)?,
                },
                ..Shown::default()
            });
        }
    }
    Ok((pictures, String::from_utf8_lossy(&output.stderr).trim().to_owned()))
}

/// Decodes the first sound with FFmpeg. Also returns its messages.
///
/// The decoder of FFmpeg for Opus is not exactly like the usual one, which it also has.
pub(crate) fn ffmpeg_sound(path: &Path, is_opus: bool) -> Result<(Vec<f32>, String), Failure> {
    let decoder: &[&str] = if is_opus { &["-c:a", "libopus"] } else { &[] };
    let output = start(
        path,
        decoder,
        &["-map", "0:a:0?", "-c:a", "pcm_f32le", "-f", "f32le", "-"],
    )?;
    let samples = output.stdout.chunks_exact(4);
    let samples = samples.map(|bytes| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let messages = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    // A file without sound is right.
    let is_silent = messages.contains("Output file does not contain any stream");
    Ok((samples.collect(), if is_silent { String::new() } else { messages }))
}

/// Decodes the sound of a file with `xmf-media`. Returns `None` when there is none, or when the codec is not supported.
pub(crate) fn our_sound(path: &Path) -> Result<Option<Vec<f32>>, Failure> {
    let mut samples = Vec::new();
    let mut add = |decoder: &mut AudioDecoder, data: &[u8], time_ns: u64, padding_ns: i64| -> Result<(), Failure> {
        let mut output = vec![0.0; decoder.max_packet_len() * decoder.channels()];
        let sound = decoder.decode(data, time_ns, padding_ns, &mut output)?;
        samples.extend(&output[..sound.len * decoder.channels()]);
        Ok(())
    };
    let is_mp4 = path.extension().is_some_and(|text| text == "mp4");
    if is_mp4 {
        let recording = Recording::parse(BufReader::new(File::open(path)?))?;
        let Some(audio) = recording.audio() else {
            return Ok(None);
        };
        let mut decoder = AudioDecoder::new(AudioCodec::Opus, &audio.codec_private, audio.codec_delay_ns())?;
        let mut frames = recording.into_frames();
        while let Some(frame) = frames.next_frame()? {
            if frame.track == xmf_mp4::Track::Audio {
                let padding_ns = i64::try_from(frame.discard_padding_ns)?;
                add(&mut decoder, frame.data, frame.timestamp_ns, padding_ns)?;
            }
        }
    } else {
        let mut reader = crate::webm::open(path)?;
        let mut tracks = reader.header().tracks.iter().enumerate();
        let Some((index, track)) = tracks.find(|(_, track)| matches!(track.settings, TrackSettings::Audio(_))) else {
            return Ok(None);
        };
        let Some(codec) = AudioCodec::from_webm(&track.codec_id) else {
            return Ok(None);
        };
        let private = track.codec_private.as_deref().unwrap_or(&[]);
        let mut decoder = AudioDecoder::new(codec, private, track.codec_delay_ns)?;
        while let Some(packet) = reader.next_frame()? {
            let frame = packet.frame;
            if usize::from(frame.track.get()) == index + 1 {
                let padding_ns = frame.discard_padding_ns.unwrap_or(0);
                add(&mut decoder, frame.data, frame.timestamp_ns, padding_ns)?;
            }
        }
    }
    Ok(Some(samples))
}
