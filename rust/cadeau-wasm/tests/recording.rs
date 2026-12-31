//! Records and plays, with the errors.

#![allow(unused_crate_dependencies)]

use core::time::Duration;

use cadeau_wasm::pictures::Content;
use cadeau_wasm::pixels::PixelFormat;
use cadeau_wasm::{Codec, EncoderOptions, Picture, WebmDecoder, WebmEncoder};

const WIDTH: u32 = 96;
const HEIGHT: u32 = 64;

fn picture(time: usize) -> Vec<u8> {
    Content::Desktop.picture(WIDTH as usize, HEIGHT as usize, time)
}

fn encoder(codec: Codec, is_live: bool) -> WebmEncoder {
    let mut options = EncoderOptions::new(codec, WIDTH, HEIGHT);
    options.is_live = is_live;
    options.speed = Some(4);
    WebmEncoder::new(&options, || Duration::ZERO).expect("the options are valid")
}

/// Timestamps, and whether the pictures are key frames.
fn play(file: Vec<u8>, codec: Codec) -> Vec<(u64, bool)> {
    let mut decoder = WebmDecoder::new(file).expect("the file is valid");
    assert_eq!(decoder.codec(), codec);
    assert_eq!(decoder.size(), (WIDTH, HEIGHT));
    let mut pictures = Vec::new();
    let mut picture = Picture::default();
    while decoder
        .next_picture(PixelFormat::Bgra, &mut picture)
        .expect("the file is valid")
    {
        assert_eq!((picture.width, picture.height), (WIDTH, HEIGHT));
        assert_eq!(picture.pixels.len(), 4 * WIDTH as usize * HEIGHT as usize);
        pictures.push((picture.timestamp, picture.is_key_frame));
    }
    pictures
}

#[test]
fn files_and_streams_have_the_same_pictures() {
    for codec in [Codec::Vp8, Codec::Vp9] {
        // The last one is 15 seconds after the first one.
        let times = [0, 100, 250, 15_000];
        let expected = [(0, true), (100, false), (250, false), (15_000, true)];

        let mut file = encoder(codec, false);
        let mut live = encoder(codec, true);
        let mut stream = Vec::new();
        let mut start_of_last = 0;
        for (i, time) in times.into_iter().enumerate() {
            for encoder in [&mut file, &mut live] {
                let is_written = encoder.add_picture(&picture(i), PixelFormat::Bgra, time, 50);
                assert!(is_written.expect("the picture is valid"));
            }
            assert!(file.take_output().is_empty());
            let output = live.take_output();
            assert!(!output.is_empty());
            start_of_last = stream.len();
            stream.extend(output);
        }
        stream.extend(live.finish().expect("there are pictures"));
        assert_eq!(play(stream.clone(), codec), expected);
        assert_eq!(play(file.finish().expect("there are pictures"), codec), expected);

        // Only the picture that is not complete is lost.
        stream.truncate(start_of_last + 50);
        assert_eq!(play(stream, codec), expected[..3]);
    }
}

/// Other programs can write such files. Small colored details keep their colors, which 4:2:0 would mix.
#[test]
fn full_color_is_played() {
    use xmf_vp9::{ChromaFormat, EncoderConfig, FrameFlags, Image, ImagePlane};
    use xmf_webm::{CodecId, Dimensions, Frame, Muxer, SegmentHeader, Track};

    // Columns of red, green and blue, with their Y, U and V.
    const COLORS: [[u8; 4]; 3] = [[0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255]];
    const SAMPLES: [[u8; 3]; 3] = [[53, 182, 17], [99, 29, 255], [255, 12, 116]];
    let planes = SAMPLES.map(|plane| {
        let row: Vec<_> = plane.into_iter().cycle().take(WIDTH as usize).collect();
        row.repeat(HEIGHT as usize)
    });
    let planes = [0, 1, 2].map(|i: usize| ImagePlane {
        data: &planes[i],
        stride: WIDTH as usize,
    });

    let mut config = EncoderConfig::new(WIDTH, HEIGHT);
    config.chroma_format = ChromaFormat::I444;
    (config.bitrate, config.max_quantizer) = (100_000, 0);
    let mut encoder = xmf_vp9::Encoder::new(config).expect("the settings are valid");
    let image = Image::with_chroma_format(WIDTH, HEIGHT, ChromaFormat::I444, planes).expect("the planes are complete");
    let packet = encoder.encode(&image, 0, 1, FrameFlags::default());
    let packet = packet
        .expect("the image is valid")
        .expect("the first frame is not dropped");

    let mut header = SegmentHeader::new("test");
    let track = Track::video(CodecId::Vp9, Dimensions::new(WIDTH, HEIGHT));
    let track = header.add_track(track).expect("the track is valid");
    let mut muxer = Muxer::new_live(Vec::new(), header).expect("the header is valid");
    let frame = Frame {
        track,
        timestamp_ns: 0,
        is_keyframe: true,
        discard_padding_ns: None,
        data: packet.data,
    };
    muxer.write_frame(frame).expect("the frame is valid");
    let file = muxer.finalize().expect("there is a frame");

    let mut decoder = WebmDecoder::new(file).expect("the file is valid");
    let mut picture = Picture::default();
    let is_shown = decoder.next_picture(PixelFormat::Bgra, &mut picture);
    assert!(is_shown.expect("the picture can be converted"));
    assert_eq!((picture.width, picture.height), (WIDTH, HEIGHT));
    for (i, pixel) in picture.pixels.chunks_exact(4).enumerate() {
        let color = COLORS[i % WIDTH as usize % 3];
        let error = pixel.iter().zip(color).map(|(a, b)| a.abs_diff(b)).max();
        assert!(error <= Some(4), "pixel {i}: {pixel:?} instead of {color:?}");
    }
}

#[test]
fn wrong_arguments_are_refused() {
    let mut encoder = encoder(Codec::Vp8, false);
    let picture = picture(0);
    let mut add = |pixels: &[u8], time, duration| encoder.add_picture(pixels, PixelFormat::Rgba, time, duration);
    assert!(add(&picture[1..], 0, 10).is_err());
    assert!(add(&picture, 0, 0).is_err());
    assert!(add(&picture, u64::MAX, 1).is_err());
    assert!(add(&picture, 20, 10).is_ok());
    assert!(add(&picture, 29, 10).is_err());
    assert!(add(&picture, 30, 10).is_ok());

    let create = |options: &EncoderOptions| WebmEncoder::new(options, || Duration::ZERO).map(|_| ());
    let mut options = EncoderOptions::new(Codec::Vp9, WIDTH, HEIGHT);
    options.speed = Some(5);
    assert!(create(&options).is_err());
    assert!(create(&EncoderOptions::new(Codec::Vp9, 0, HEIGHT)).is_err());
    assert!(create(&EncoderOptions::new(Codec::Vp8, 20_000, HEIGHT)).is_err());

    assert!(WebmDecoder::new(Vec::new()).is_err());
    assert!(WebmDecoder::new(vec![0; 1000]).is_err());
}

#[test]
fn a_recording_without_pictures_is_an_error() {
    assert!(encoder(Codec::Vp9, false).finish().is_err());
}
