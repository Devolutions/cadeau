//! Compares the conversion of all formats with the formulas of ITU-T H.273, in floating point.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.
#![allow(clippy::unwrap_used)]

mod support;

use support::noise;
use xmf_color::{
    yuv420_to_bgra, yuv444_to_bgra, yuv_to_bgra, ChromaFormat, ConvertError, Matrix, Plane, PlaneMut, PlaneName, Range,
    Size, Yuv420, Yuv444, YuvFormat, YuvImage,
};

const CHROMA: [ChromaFormat; 5] = [
    ChromaFormat::Monochrome,
    ChromaFormat::I420,
    ChromaFormat::I422,
    ChromaFormat::I440,
    ChromaFormat::I444,
];

const MATRICES: [Matrix; 6] = [
    Matrix::Identity,
    Matrix::Bt709,
    Matrix::Fcc,
    Matrix::Bt601,
    Matrix::Smpte240,
    Matrix::Bt2020,
];

/// Horizontal and vertical size of the blocks.
fn steps(chroma: ChromaFormat) -> (usize, usize) {
    match chroma {
        ChromaFormat::I420 => (2, 2),
        ChromaFormat::I422 => (2, 1),
        ChromaFormat::I440 => (1, 2),
        _ => (1, 1),
    }
}

/// Returns B, G and R.
fn expected(format: YuvFormat, [y, u, v]: [u16; 3]) -> [f64; 3] {
    let scale = f64::from(1u32 << (format.bit_depth - 8));
    let highest = 256.0 * scale - 1.0;
    let middle = 128.0 * scale;
    let [y, u, v] = [y, u, v].map(f64::from);
    let luma = |sample: f64| match format.range {
        Range::Studio => (sample / scale - 16.0) / 219.0,
        Range::Full => sample / highest,
    };
    let chroma = |sample: f64| match format.range {
        Range::Studio => (sample - middle) / scale / 224.0,
        Range::Full => (sample - middle) / highest,
    };
    let (kr, kb) = match format.matrix {
        Matrix::Identity => return [u, y, v].map(|sample| (luma(sample) * 255.0).clamp(0.0, 255.0)),
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Fcc => (0.30, 0.11),
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Smpte240 => (0.212, 0.087),
        Matrix::Bt2020 => (0.2627, 0.0593),
    };
    let (y, u, v) = (luma(y), chroma(u), chroma(v));
    let r = y + 2.0 * (1.0 - kr) * v;
    let b = y + 2.0 * (1.0 - kb) * u;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    [b, g, r].map(|color| (color * 255.0).clamp(0.0, 255.0))
}

/// Random samples, with the lowest and highest ones too.
fn samples(seed: u32, count: usize, bit_depth: u8) -> Vec<u16> {
    let highest = (1u16 << bit_depth) - 1;
    let to_sample = |bytes: &[u8]| match bytes[2] % 8 {
        0 => 0,
        1 => highest,
        _ => u16::from_ne_bytes([bytes[0], bytes[1]]) & highest,
    };
    noise(seed, count * 3).chunks_exact(3).map(to_sample).collect()
}

fn to_bytes(samples: &[u16], bit_depth: u8) -> Vec<u8> {
    if bit_depth > 8 {
        samples.iter().flat_map(|sample| sample.to_ne_bytes()).collect()
    } else {
        samples.iter().map(|sample| u8::try_from(*sample).unwrap()).collect()
    }
}

fn formats() -> impl Iterator<Item = YuvFormat> {
    [8, 10, 12].into_iter().flat_map(|bit_depth| {
        CHROMA.into_iter().flat_map(move |chroma| {
            MATRICES.into_iter().flat_map(move |matrix| {
                [Range::Studio, Range::Full].map(|range| YuvFormat {
                    bit_depth,
                    chroma,
                    matrix,
                    range,
                })
            })
        })
    })
}

#[test]
fn all_formats_have_the_right_colors() {
    for (seed, format) in (1..).zip(formats()) {
        if format.matrix == Matrix::Identity && format.chroma != ChromaFormat::I444 {
            continue;
        }
        // These have the factors of C, which are less exact.
        let is_like_c = matches!(format.chroma, ChromaFormat::I420 | ChromaFormat::I444)
            && (format.bit_depth, format.matrix, format.range) == (8, Matrix::Bt709, Range::Full);
        let (step_x, step_y) = steps(format.chroma);
        for (width, height) in [(1usize, 1usize), (2, 3), (7, 2), (8, 1), (9, 4), (131, 21)] {
            let (stride, chroma_stride) = (width + 3, width.div_ceil(step_x) + 1);
            let chroma_height = height.div_ceil(step_y);
            let planes = [
                samples(seed, stride * height, format.bit_depth),
                samples(seed + 1000, chroma_stride * chroma_height, format.bit_depth),
                samples(seed + 2000, chroma_stride * chroma_height, format.bit_depth),
            ];
            let bytes = planes.each_ref().map(|plane| to_bytes(plane, format.bit_depth));
            let sample_len = if format.bit_depth > 8 { 2 } else { 1 };
            let strides = [stride, chroma_stride, chroma_stride].map(|stride| stride * sample_len);
            let plane = |index: usize| Plane {
                data: &bytes[index],
                stride: strides[index],
            };
            let image = YuvImage {
                planes: [plane(0), plane(1), plane(2)],
                format,
            };
            let bgra_stride = width * 4 + 5;
            let mut bgra = vec![7; bgra_stride * height];
            let mut output = PlaneMut {
                data: &mut bgra,
                stride: bgra_stride,
            };
            yuv_to_bgra(&image, &mut output, Size { width, height }).unwrap();

            for (line, row) in bgra.chunks_exact(bgra_stride).enumerate() {
                assert!(row[width * 4..].iter().all(|byte| *byte == 7));
                for (x, pixel) in row[..width * 4].chunks_exact(4).enumerate() {
                    let at = line / step_y * chroma_stride + x / step_x;
                    let chroma = |index: usize| match format.chroma {
                        ChromaFormat::Monochrome => 1 << (format.bit_depth - 1),
                        _ => planes[index][at],
                    };
                    let expected = expected(format, [planes[0][line * stride + x], chroma(1), chroma(2)]);
                    assert_eq!(pixel[3], 255);
                    for (color, expected) in pixel.iter().zip(expected) {
                        let difference = (f64::from(*color) - expected).abs();
                        assert!(
                            difference < if is_like_c { 2.0 } else { 0.6 },
                            "{format:?}: {pixel:?} {expected}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn recordings_have_the_same_colors_as_before() {
    let size = Size { width: 33, height: 5 };
    let (y, u, v) = (noise(1, 33 * 5), noise(2, 17 * 3), noise(3, 17 * 3));
    let planes = [(&y, 33), (&u, 17), (&v, 17)].map(|(data, stride)| Plane { data, stride });
    let mut results = [vec![0; 33 * 4 * 5], vec![0; 33 * 4 * 5]];
    let [old, new] = results.each_mut().map(|data| PlaneMut { data, stride: 33 * 4 });
    let [mut old, mut new] = [old, new];
    let [y, u, v] = planes;
    yuv420_to_bgra(Yuv420 { y, u, v }, &mut old, size).unwrap();
    let format = |chroma| YuvFormat {
        bit_depth: 8,
        chroma,
        matrix: Matrix::Bt709,
        range: Range::Full,
    };
    let image = YuvImage {
        planes,
        format: format(ChromaFormat::I420),
    };
    yuv_to_bgra(&image, &mut new, size).unwrap();
    assert_eq!(results[0], results[1]);

    let samples = [4, 5, 6].map(|seed| noise(seed, 33 * 5));
    let planes = samples.each_ref().map(|data| Plane { data, stride: 33 });
    let [old, new] = results.each_mut().map(|data| PlaneMut { data, stride: 33 * 4 });
    let [mut old, mut new] = [old, new];
    let [y, u, v] = planes;
    yuv444_to_bgra(Yuv444 { y, u, v }, &mut old, size).unwrap();
    let image = YuvImage {
        planes,
        format: format(ChromaFormat::I444),
    };
    yuv_to_bgra(&image, &mut new, size).unwrap();
    assert_eq!(results[0], results[1]);
}

#[test]
fn impossible_images_are_refused() {
    let format = YuvFormat {
        bit_depth: 10,
        chroma: ChromaFormat::I422,
        matrix: Matrix::Bt601,
        range: Range::Studio,
    };
    let size = Size { width: 5, height: 2 };
    let convert = |format: YuvFormat, lens: [usize; 3], strides: [usize; 3], bgra: (usize, usize), size: Size| {
        let data = [0; 100];
        let plane = |index: usize| Plane {
            data: &data[..lens[index]],
            stride: strides[index],
        };
        let mut out = vec![7; bgra.0];
        let mut output = PlaneMut {
            data: &mut out,
            stride: bgra.1,
        };
        let image = YuvImage {
            planes: [plane(0), plane(1), plane(2)],
            format,
        };
        let result = yuv_to_bgra(&image, &mut output, size);
        assert!(result.is_ok() || out.iter().all(|byte| *byte == 7));
        result
    };
    let (lens, strides) = ([20, 12, 12], [10, 6, 6]);
    assert_eq!(convert(format, lens, strides, (40, 20), size), Ok(()));
    let short = |plane, len, required| Err(ConvertError::BufferTooSmall { plane, len, required });
    assert_eq!(
        convert(format, [19, 12, 12], strides, (40, 20), size),
        short(PlaneName::Y, 19, 20)
    );
    assert_eq!(
        convert(format, [20, 11, 12], strides, (40, 20), size),
        short(PlaneName::U, 11, 12)
    );
    assert_eq!(
        convert(format, [20, 12, 11], strides, (40, 20), size),
        short(PlaneName::V, 11, 12)
    );
    assert_eq!(
        convert(format, lens, strides, (39, 20), size),
        short(PlaneName::Bgra, 39, 40)
    );
    let error = ConvertError::StrideTooSmall {
        plane: PlaneName::U,
        stride: 5,
        required: 6,
    };
    assert_eq!(convert(format, lens, [10, 5, 6], (40, 20), size), Err(error));
    // The missing planes are not checked.
    let gray = YuvFormat {
        chroma: ChromaFormat::Monochrome,
        ..format
    };
    assert_eq!(convert(gray, [20, 0, 0], [10, 0, 0], (40, 20), size), Ok(()));

    let empty = Size { width: 0, height: 9 };
    assert_eq!(convert(format, [0; 3], [0; 3], (0, 0), empty), Ok(()));
    let huge = Size {
        width: usize::MAX / 2,
        height: 2,
    };
    assert_eq!(
        convert(format, lens, strides, (40, 20), huge),
        Err(ConvertError::SizeOverflow { size: huge })
    );
    for wrong in [
        YuvFormat { bit_depth: 7, ..format },
        YuvFormat {
            bit_depth: 13,
            ..format
        },
        YuvFormat {
            matrix: Matrix::Identity,
            ..format
        },
    ] {
        assert_eq!(
            convert(wrong, lens, strides, (40, 20), size),
            Err(ConvertError::UnsupportedFormat { format: wrong })
        );
    }
}
