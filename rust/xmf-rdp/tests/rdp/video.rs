//! Videos in their own channel.

use xmf_h264::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane};
use xmf_rdp::{parameter_sets, DecodeError, Surface, VideoDecoder};

use crate::server::BYTES_PER_PIXEL;

const SIZE: [usize; 2] = [100, 60];
const MAX_PIXELS: u64 = 1920 * 1088;
/// `nal_unit_type` of a sequence parameter set, a picture parameter set and an IDR slice, with their first bits.
const SEQUENCE: u8 = 0x67;
const PICTURE: u8 = 0x68;

/// Encodes three pictures of one color, given as Y, U and V.
fn samples(color: [u8; 3]) -> Vec<Vec<u8>> {
    let mut encoder = Encoder::new(EncoderConfig::new(100, 60)).unwrap();
    let plane = |value: u8, stride: usize| ImagePlane {
        data: vec![value; stride * 60].leak(),
        stride,
    };
    let planes = [plane(color[0], 100), plane(color[1], 50), plane(color[2], 50)];
    let image = Image::new(100, 60, planes).unwrap();
    let encode = |i: i64| {
        encoder
            .encode(&image, i * 33, FrameFlags::default())
            .unwrap()
            .unwrap()
            .data
            .to_vec()
    };
    (0..3).map(encode).collect()
}

/// Removes the parameter sets, as a server does that sends them in another message.
fn without(sample: &[u8], sets: &[u8]) -> Vec<u8> {
    let start = sample
        .windows(4)
        .position(|bytes| bytes[..3] == [0, 0, 1] && ![SEQUENCE, PICTURE].contains(&bytes[3]));
    assert!(sample.len() > sets.len());
    sample[start.unwrap()..].to_vec()
}

#[test]
fn the_parameter_sets_can_come_before_the_video() {
    // Red in BT.601, from 16 to 235. BT.709 would give a green of 24 with these samples.
    let samples = samples([81, 90, 240]);
    let sets = parameter_sets(&samples[0]);
    assert_eq!(sets.windows(3).filter(|bytes| *bytes == [0, 0, 1]).count(), 2);
    assert!(parameter_sets(&samples[1]).is_empty());
    let first = without(&samples[0], &sets);

    assert!(VideoDecoder::new(&[], MAX_PIXELS).unwrap().decode(&first).is_err());
    let mut decoder = VideoDecoder::new(&sets, MAX_PIXELS).unwrap();
    for sample in [&first, &samples[1], &samples[2]] {
        let frame = decoder.decode(sample).unwrap().unwrap();
        assert_eq!([frame.width(), frame.height()], SIZE);
        assert!(!frame.is_late());
        // The surface is less wide and higher than the picture.
        let (width, height) = (90, 70);
        let stride = width * BYTES_PER_PIXEL + 8;
        let mut data = vec![7; stride * height];
        let surface = Surface {
            data: &mut data,
            stride,
            width,
            height,
        };
        frame.draw(surface).unwrap();
        for (y, row) in data.chunks(stride).enumerate() {
            for (x, pixel) in row.chunks(BYTES_PER_PIXEL).enumerate() {
                if x < width && y < SIZE[1] {
                    assert!(
                        pixel[0] < 12 && pixel[1] < 12 && pixel[2] > 243 && pixel[3] == 255,
                        "{pixel:?}"
                    );
                } else {
                    assert_eq!(pixel, [7; BYTES_PER_PIXEL]);
                }
            }
        }
        let surface = Surface {
            data: &mut data[..100],
            stride,
            width,
            height,
        };
        assert!(frame.draw(surface).is_err());
    }
}

#[test]
fn after_a_loss_a_key_frame_is_needed() {
    let samples = samples([100, 128, 128]);
    let mut decoder = VideoDecoder::new(&[], MAX_PIXELS).unwrap();
    assert_eq!(decoder.decode(&samples[1]).err(), Some(DecodeError::KeyFrameRequired));
    assert!(decoder.decode(&samples[0]).unwrap().is_some());
    assert!(decoder.decode(&samples[1][..samples[1].len() / 2]).is_err());
    assert_eq!(decoder.decode(&samples[2]).err(), Some(DecodeError::KeyFrameRequired));
    assert!(decoder.decode(&samples[0]).unwrap().is_some());
    // A limit of the size.
    assert!(VideoDecoder::new(&[], 1000).unwrap().decode(&samples[0]).is_err());
}

#[test]
fn parameter_sets_accept_anything() {
    assert!(parameter_sets(&[]).is_empty());
    assert!(parameter_sets(&[0, 0, 1]).is_empty());
    assert!(parameter_sets(&[0, 0, 0, 0, 0, 1, 0, 0, 1]).is_empty());
    assert_eq!(parameter_sets(&[9, 0, 0, 1, SEQUENCE]), [0, 0, 0, 1, SEQUENCE]);
    // The zeros after a set are not part of it.
    let stream = [0, 0, 1, PICTURE, 4, 0, 0, 0, 0, 0, 1, 0x65, 1, 0, 0, 1, SEQUENCE, 5, 0];
    assert_eq!(
        parameter_sets(&stream),
        [0, 0, 0, 1, PICTURE, 4, 0, 0, 0, 1, SEQUENCE, 5]
    );
}
