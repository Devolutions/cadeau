//! Streams that are not in 4:2:0 with 8 bits.

use xmf_h264::{access_units, ChromaFormat, DecodeError, Decoder, DecoderConfig};

#[cfg(feature = "deep-color")]
use crate::media::DEEP_FORMATS;
use crate::media::{decode, decode_packets, fixture, Decoded, FORMATS};

fn any_format() -> Decoder {
    Decoder::new(DecoderConfig {
        any_format: true,
        ..DecoderConfig::default()
    })
}

#[test]
fn every_format_gives_the_right_frames() {
    let result = decode_packets(&mut any_format(), access_units(&fixture(FORMATS)));
    assert_eq!(result, Decoded::expected(FORMATS));
}

#[cfg(feature = "deep-color")]
#[test]
fn every_depth_gives_the_right_frames() {
    let result = decode_packets(&mut any_format(), access_units(&fixture(DEEP_FORMATS)));
    assert_eq!(result, Decoded::expected(DEEP_FORMATS));
}

#[test]
fn chroma_planes_have_the_size_of_the_format() {
    let data = fixture(FORMATS);
    let mut decoder = any_format();
    let mut formats = Vec::new();
    for packet in access_units(&data) {
        decoder.decode(packet).expect("the packet is valid");
        while let Some(frame) = decoder.next_frame() {
            let format = frame.chroma_format();
            let (width, height) = (frame.width(), frame.height());
            let expected = match format {
                ChromaFormat::Gray | ChromaFormat::Yuv420 => (width.div_ceil(2), height.div_ceil(2)),
                ChromaFormat::Yuv422 => (width.div_ceil(2), height),
                ChromaFormat::Yuv444 => (width, height),
            };
            let [luma, cb, cr] = frame.planes();
            assert_eq!((luma.width(), luma.height()), (width, height));
            for chroma in [cb, cr] {
                assert_eq!((chroma.width(), chroma.height()), expected);
                if format == ChromaFormat::Gray {
                    assert!(chroma.rows().flatten().all(|&sample| sample == 128));
                }
            }
            assert_eq!(frame.bit_depths(), [8, 8]);
            if formats.last() != Some(&format) {
                formats.push(format);
            }
        }
    }
    assert_eq!(formats.len(), 6, "{formats:?}");
    assert_eq!(
        formats[..3],
        [ChromaFormat::Gray, ChromaFormat::Yuv422, ChromaFormat::Yuv444]
    );
    assert_eq!(
        formats[3..],
        [ChromaFormat::Yuv420, ChromaFormat::Yuv422, ChromaFormat::Yuv444]
    );
}

/// Programs that do not ask for it never get planes of other sizes.
#[test]
fn other_formats_are_errors_by_default() {
    let result = decode(&fixture(FORMATS));
    assert!(matches!(result.result, Err(DecodeError::Unsupported(_))));
    // Gray and lossless frames look like the others.
    let mut decoder = Decoder::default();
    for packet in access_units(&fixture(FORMATS)) {
        let _ = decoder.decode(packet);
        while let Some(frame) = decoder.next_frame() {
            assert!(matches!(
                frame.chroma_format(),
                ChromaFormat::Gray | ChromaFormat::Yuv420
            ));
        }
    }
}
