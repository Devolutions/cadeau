//! Makes the recordings for `web/check.mjs`, which plays them in a browser.
//!
//! The upper half of the picture is gray, and gets lighter by the same amount each second: its color tells the time. The lower half
//! has noise, so that the files are not too small. Each file has 60 seconds, 10 pictures per second and an event every 500 ms.
//!
//! ```sh
//! cargo run --release -p cadeau-player --example test_files -- FOLDER
//! ```

#![allow(unused_crate_dependencies)] // Those of the library.

use std::error::Error;
use std::fs::{create_dir_all, File};
use std::path::{Path, PathBuf};

use xmf_mp4::{Codec, MovieHeader, VideoTrack};
use xmf_webm::{Chapter, CodecId, Dimensions, Encryption, Frame, Muxer, SegmentHeader, Tag, TextCue, TextKind, Track};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const WIDTH: u32 = 320;
const HEIGHT: u32 = 180;
const PICTURES_PER_SECOND: u64 = 10;
const SECONDS: u64 = 60;
const MS: u64 = 1_000_000;

/// Same as in `web/check.mjs`.
const KEY_ID: &[u8] = b"test key";
const KEY: [u8; 16] = *b"0123456789abcdef";

struct Picture {
    time_ns: u64,
    is_key: bool,
    data: Vec<u8>,
}

/// Returns the time and the luma of each picture.
fn pictures() -> impl Iterator<Item = (u64, Vec<u8>)> {
    (0..SECONDS * PICTURES_PER_SECOND).map(|number| {
        let second = u8::try_from(number / PICTURES_PER_SECOND).unwrap_or(u8::MAX);
        let half = (WIDTH * HEIGHT / 2) as usize;
        let mut luma = vec![40 + 3 * second; half];
        let mut random = 1 + u32::from(second);
        luma.extend((0..half).map(|_| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            64 + (random.to_be_bytes()[0] >> 1)
        }));
        (number * 1000 / PICTURES_PER_SECOND, luma)
    })
}

fn vp8() -> Result<Vec<Picture>> {
    let mut encoder = xmf_vp8::Encoder::new(xmf_vp8::EncoderConfig::new(WIDTH, HEIGHT))?;
    let chroma = vec![128; (WIDTH * HEIGHT / 4) as usize];
    let mut pictures = Vec::new();
    for (time_ms, luma) in self::pictures() {
        let plane = |data, width| xmf_vp8::ImagePlane {
            data,
            stride: width as usize,
        };
        let planes = [
            plane(&luma, WIDTH),
            plane(&chroma, WIDTH / 2),
            plane(&chroma, WIDTH / 2),
        ];
        let image = xmf_vp8::Image::new(WIDTH, HEIGHT, planes)?;
        let mut flags = xmf_vp8::FrameFlags::default();
        flags.force_key_frame = time_ms % 5000 == 0;
        if let Some(packet) = encoder.encode(&image, i64::try_from(time_ms)?, 100, flags)? {
            pictures.push(Picture {
                time_ns: time_ms * MS,
                is_key: packet.is_key_frame,
                data: packet.data.to_vec(),
            });
        }
    }
    Ok(pictures)
}

fn h264() -> Result<Vec<Picture>> {
    let mut encoder = xmf_h264::Encoder::new(xmf_h264::EncoderConfig::new(WIDTH, HEIGHT))?;
    let chroma = vec![128; (WIDTH * HEIGHT / 4) as usize];
    let mut pictures = Vec::new();
    for (time_ms, luma) in self::pictures() {
        let plane = |data, width| xmf_h264::ImagePlane {
            data,
            stride: width as usize,
        };
        let planes = [
            plane(&luma, WIDTH),
            plane(&chroma, WIDTH / 2),
            plane(&chroma, WIDTH / 2),
        ];
        let image = xmf_h264::Image::new(WIDTH, HEIGHT, planes)?;
        let mut flags = xmf_h264::FrameFlags::default();
        flags.force_key_frame = time_ms % 5000 == 0;
        if let Some(packet) = encoder.encode(&image, i64::try_from(time_ms)?, flags)? {
            pictures.push(Picture {
                time_ns: time_ms * MS,
                is_key: packet.is_key_frame,
                data: packet.data.to_vec(),
            });
        }
    }
    Ok(pictures)
}

/// Kinds and texts, some of which would do something if they were HTML.
fn events() -> impl Iterator<Item = (u64, String, String)> {
    const EVENTS: [(&str, &str); 6] = [
        ("window", "Réglages - C:\\Users\\test"),
        ("clipboard", "<img src=x onerror=\"window.attacked = true\">"),
        ("key", "Ctrl+S"),
        ("window", "two\nlines"),
        ("<script>window.attacked = true</script>", "\u{202E}txet"),
        ("url", "javascript:window.attacked=true"),
    ];
    (0..SECONDS * 2)
        .zip(EVENTS.into_iter().cycle())
        .map(|(number, (kind, text))| {
            let time_ns = number * 500 * MS;
            (time_ns, kind.to_owned(), format!("{text} {number}"))
        })
}

fn write_webm(path: &Path, pictures: &[Picture], is_encrypted: bool, is_live: bool) -> Result<()> {
    let mut header = SegmentHeader::new("cadeau-player");
    header.has_event_list = !is_live;
    header.tags = vec![Tag::new("USER", "<b>José</b>")];
    if !is_live {
        header.chapters = vec![
            Chapter::new(0, "First part"),
            Chapter::new(30_000 * MS, "<i>Second</i> part"),
        ];
    }
    let encryption = is_encrypted.then(|| Encryption::new(KEY_ID));
    let mut video = Track::video(CodecId::Vp8, Dimensions::new(WIDTH, HEIGHT));
    video.encryption.clone_from(&encryption);
    let mut text = Track::text(TextKind::Metadata);
    text.name = Some(b"Events".to_vec());
    text.encryption = encryption;
    let video = header.add_track(video)?;
    let text = header.add_track(text)?;
    let file = File::create(path)?;
    let mut muxer = if is_live {
        Muxer::new_live(file, header)?
    } else {
        Muxer::new_seekable(file, header)?
    };
    if is_encrypted {
        muxer.set_cipher(xmf_aes::Aes128::new(&KEY), 1)?;
    }
    let mut events = events().peekable();
    for picture in pictures {
        muxer.write_frame(Frame {
            track: video,
            timestamp_ns: picture.time_ns,
            is_keyframe: picture.is_key,
            discard_padding_ns: None,
            data: &picture.data,
        })?;
        while let Some((time_ns, kind, content)) = events.next_if(|event| event.0 <= picture.time_ns) {
            let mut cue = TextCue::new(&content);
            cue.identifier = &kind;
            muxer.write_text(text, time_ns, Some(0), &cue)?;
        }
    }
    muxer.finalize()?;
    Ok(())
}

fn write_mp4(path: &Path, pictures: &[Picture]) -> Result<()> {
    let mut header = MovieHeader::new(VideoTrack::new(Codec::H264));
    header.events = true;
    header.tags = vec![("USER".to_owned(), "<b>José</b>".to_owned())];
    let mut muxer = xmf_mp4::Muxer::new_seekable(File::create(path)?, header)?;
    let mut events = events().peekable();
    for picture in pictures {
        let frame = xmf_mp4::Frame::video(picture.time_ns, picture.is_key, &picture.data);
        muxer.write_frame(frame)?;
        while let Some((time_ns, kind, content)) = events.next_if(|event| event.0 <= picture.time_ns) {
            muxer.write_event(time_ns, &kind, &content)?;
        }
    }
    muxer.finalize()?;
    Ok(())
}

fn main() -> Result<()> {
    let folder = PathBuf::from(std::env::args_os().nth(1).ok_or("the folder of the files is missing")?);
    create_dir_all(&folder)?;
    let pictures = vp8()?;
    write_webm(&folder.join("clear.webm"), &pictures, false, false)?;
    write_webm(&folder.join("live.webm"), &pictures, false, true)?;
    write_webm(&folder.join("encrypted.webm"), &pictures, true, false)?;
    write_mp4(&folder.join("clear.mp4"), &h264()?)?;
    Ok(())
}
