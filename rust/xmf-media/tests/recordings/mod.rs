//! Recordings of plain pictures, whose level tells which one it is. The tests of `cadeau-cli` use them too.

use std::io::Cursor;
use std::path::PathBuf;
use std::time::Duration;
use std::{env, fs, process};

use xmf_media::{Container, VideoCodec};
use xmf_webm::{Av1Config, CodecId, Colour, Dimensions, Frame, Muxer, SegmentHeader, Track, TrackNumber, Vp9Config};

pub(crate) const WIDTH: u32 = 160;
pub(crate) const HEIGHT: u32 = 96;

/// The codecs of this build.
pub(crate) fn codecs() -> impl Iterator<Item = VideoCodec> {
    let codecs = [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1, VideoCodec::H264];
    codecs.into_iter().filter(|codec| codec.is_supported())
}

/// Number of pictures of a recording.
pub(crate) const PICTURES: u8 = 20;
/// Time between two pictures.
pub(crate) const STEP_NS: u64 = 200_000_000;
/// There is a key frame every so many pictures.
pub(crate) const KEY_FRAMES: u8 = 5;

/// Encoded picture.
pub(crate) struct Packet {
    pub(crate) time_ns: u64,
    pub(crate) is_key_frame: bool,
    pub(crate) data: Vec<u8>,
}

/// File that is removed at the end of a test.
pub(crate) struct TempFile(pub(crate) PathBuf);

impl TempFile {
    pub(crate) fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("xmf-media-{}-{name}", process::id())))
    }

    pub(crate) fn with(name: &str, data: &[u8]) -> Self {
        let file = Self::new(name);
        fs::write(&file.0, data).unwrap();
        file
    }
}

/// Returns the formats of files that can have a codec.
#[allow(dead_code)] // Only for conversions.
pub(crate) fn containers(codec: VideoCodec) -> impl Iterator<Item = Container> {
    let all = [Container::WebM, Container::Mp4].into_iter();
    all.filter(move |container| container.supports(codec))
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Level of a picture, which is also the one of the BGRA pixels.
pub(crate) fn level(index: u8) -> u8 {
    30 + index * 10
}

/// Encodes the pictures.
pub(crate) fn encode(codec: VideoCodec) -> Vec<Packet> {
    encode_with(codec, |index, _, _| level(index))
}

/// Encodes grey pictures. `pixel` gets the number of the picture, and the column and the row.
pub(crate) fn encode_with(codec: VideoCodec, pixel: impl Fn(u8, u32, u32) -> u8) -> Vec<Packet> {
    let chroma = vec![128; (WIDTH / 2 * HEIGHT / 2) as usize];
    let mut encoder = Encoder::new(codec);
    (0..PICTURES)
        .map(|index| {
            let pixel = |position| pixel(index, position % WIDTH, position / WIDTH);
            let luma: Vec<u8> = (0..WIDTH * HEIGHT).map(pixel).collect();
            let is_key_frame = index % KEY_FRAMES == 0;
            Packet {
                time_ns: u64::from(index) * STEP_NS,
                is_key_frame,
                data: encoder.encode([&luma, &chroma, &chroma], index, is_key_frame),
            }
        })
        .collect()
}

/// Makes the header of a WebM file for these packets.
pub(crate) fn webm_header(codec: VideoCodec, first: &[u8]) -> (SegmentHeader, TrackNumber) {
    let size = Dimensions::new(WIDTH, HEIGHT);
    let mut track = match codec {
        VideoCodec::Vp8 => Track::video(CodecId::Vp8, size),
        VideoCodec::Vp9 => Track::vp9(&Vp9Config::from_packet(first).unwrap()),
        _ => Track::av1(&Av1Config::from_packet(first).unwrap()),
    };
    track.video_settings_mut().unwrap().colour = Some(Colour::full_range_bt709());
    let mut header = SegmentHeader::new("test");
    let number = header.add_track(track).unwrap();
    (header, number)
}

/// Makes a recording: MP4 for H.264, and WebM for the other codecs.
pub(crate) fn recording(codec: VideoCodec) -> Vec<u8> {
    recording_of(codec, &encode(codec))
}

/// Makes a recording of these packets, as [`recording`] does.
pub(crate) fn recording_of(codec: VideoCodec, packets: &[Packet]) -> Vec<u8> {
    let end_ns = u64::from(PICTURES) * STEP_NS;
    if codec == VideoCodec::H264 {
        let mut video = xmf_mp4::VideoTrack::new(xmf_mp4::Codec::H264);
        video.colour = Some(xmf_mp4::Colour::full_range_bt709());
        let header = xmf_mp4::MovieHeader::new(video);
        let mut muxer = xmf_mp4::Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        for packet in packets {
            let frame = xmf_mp4::Frame::video(packet.time_ns, packet.is_key_frame, &packet.data);
            muxer.write_frame(frame).unwrap();
        }
        return muxer.finalize_at(end_ns).unwrap().into_inner();
    }
    let (header, track) = webm_header(codec, &packets[0].data);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in packets {
        muxer.write_frame(frame(track, packet)).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

pub(crate) fn frame(track: TrackNumber, packet: &Packet) -> Frame<'_> {
    Frame {
        track,
        timestamp_ns: packet.time_ns,
        is_keyframe: packet.is_key_frame,
        discard_padding_ns: None,
        data: &packet.data,
    }
}

pub(crate) enum Encoder {
    Vp8(Box<xmf_vp8::Encoder>),
    Vp9(Box<xmf_vp9::Encoder>),
    Av1(Box<xmf_av1::Encoder>),
    H264(Box<xmf_h264::Encoder>),
}

impl Encoder {
    pub(crate) fn new(codec: VideoCodec) -> Self {
        match codec {
            VideoCodec::Vp8 => {
                let mut config = xmf_vp8::EncoderConfig::new(WIDTH, HEIGHT);
                config.timebase.denominator = 5;
                config.bitrate = 2000;
                Self::Vp8(Box::new(xmf_vp8::Encoder::new(config).unwrap()))
            }
            VideoCodec::Vp9 => {
                let mut config = xmf_vp9::EncoderConfig::new(WIDTH, HEIGHT);
                config.timebase.denominator = 5;
                config.bitrate = 2000;
                Self::Vp9(Box::new(xmf_vp9::Encoder::new(config).unwrap()))
            }
            VideoCodec::Av1 => {
                let mut config = xmf_av1::EncoderConfig::new(WIDTH, HEIGHT);
                config.bitrate = 2000;
                (config.matrix_coefficients, config.is_full_range) = (1, true);
                Self::Av1(Box::new(xmf_av1::Encoder::new(config).unwrap()))
            }
            _ => Self::H264(Box::new(
                xmf_h264::Encoder::new(xmf_h264::EncoderConfig::new(WIDTH, HEIGHT)).unwrap(),
            )),
        }
    }

    pub(crate) fn encode(&mut self, planes: [&[u8]; 3], index: u8, is_key_frame: bool) -> Vec<u8> {
        let strides = [WIDTH, WIDTH / 2, WIDTH / 2];
        macro_rules! image {
            ($name:ident) => {{
                let plane = |i: usize| $name::ImagePlane {
                    data: planes[i],
                    stride: strides[i] as usize,
                };
                $name::Image::new(WIDTH, HEIGHT, [plane(0), plane(1), plane(2)]).unwrap()
            }};
        }
        macro_rules! flags {
            ($name:ident) => {{
                let mut flags = $name::FrameFlags::default();
                flags.force_key_frame = is_key_frame;
                flags
            }};
        }
        match self {
            Self::Vp8(encoder) => {
                let packet = encoder.encode(&image!(xmf_vp8), index.into(), 1, flags!(xmf_vp8));
                packet.unwrap().unwrap().data.to_vec()
            }
            Self::Vp9(encoder) => {
                let packet = encoder.encode(&image!(xmf_vp9), index.into(), 1, flags!(xmf_vp9));
                packet.unwrap().unwrap().data.to_vec()
            }
            Self::Av1(encoder) => {
                let time = Duration::from_nanos(u64::from(index) * STEP_NS);
                encoder.encode(&image!(xmf_av1), time, is_key_frame).unwrap().data
            }
            Self::H264(encoder) => {
                let packet = encoder.encode(&image!(xmf_h264), i64::from(index) * 200, flags!(xmf_h264));
                packet.unwrap().unwrap().data.to_vec()
            }
        }
    }
}
