//! Checks that all functions return the same bytes as the plain ones.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use core::num::NonZeroI16;

use support::{
    cases, check_compare, check_join, check_move, check_packed, check_split, muts, refs, scalar, Buffer, Chroma,
    Direction, Noise,
};
use xmf_xpp::{Plane, PlaneError, PlaneMut, PlaneName, Rect, Size};

#[test]
fn copies_match() {
    check_packed(cases(), |_| {}, xmf_xpp::copy_rect, scalar::copy_rect);
}

#[test]
fn moves_match() {
    let directions = [Direction::Down, Direction::Up];
    check_move(&directions, xmf_xpp::move_rect, scalar::move_rect);
}

#[test]
fn comparisons_match() {
    check_compare(cases(), 4, xmf_xpp::compare32, scalar::compare32);
    check_compare(cases(), 1, xmf_xpp::compare8, scalar::compare8);
}

/// All lengths of a row, because the search has several parts, with a change at each place where one can start or end.
#[test]
fn comparisons_match_for_all_lengths() {
    let height = 6;
    for width in 1..=600 {
        let stride = isize::try_from(width).expect("small");
        let first = vec![7; width * height];
        let near = |x: usize| [x.saturating_sub(1), x, x + 1];
        let places = (0..=width).step_by(16).flat_map(near).chain(near(width - 1));
        for (index, x) in places.filter(|x| *x < width).enumerate() {
            let mut second = first.clone();
            second[index % height * width + x] = 8;
            let images = [&first, &second].map(|image| Plane::new(image, stride));
            let check = |size, compare: Compare, expected: Compare| {
                let result = compare(images[0], images[1], size);
                assert!(matches!(result, Ok(Some(_))), "width {width}, column {x}");
                assert_eq!(
                    result,
                    expected(images[0], images[1], size),
                    "width {width}, column {x}"
                );
            };
            check(Size { width, height }, xmf_xpp::compare8, scalar::compare8);
            if width % 4 == 0 {
                let size = Size {
                    width: width / 4,
                    height,
                };
                check(size, xmf_xpp::compare32, scalar::compare32);
            }
        }
    }
}

type Compare = fn(Plane<'_, u8>, Plane<'_, u8>, Size) -> Result<Option<Rect>, PlaneError>;

#[test]
fn alpha_matches() {
    check_packed(cases(), |_| {}, xmf_xpp::multiply_alpha, scalar::multiply_alpha);
    check_packed(cases(), |_| {}, xmf_xpp::unmultiply_alpha, scalar::unmultiply_alpha);
}

/// All pairs of a color and an alpha, in both forms of the functions.
#[test]
fn alpha_matches_for_all_values() {
    let size = Size {
        width: 256,
        height: 256,
    };
    let bytes = || 0..=u8::MAX;
    let image: Vec<u8> = bytes()
        .flat_map(|alpha| bytes().flat_map(move |color| [color, !color, color ^ 0x55, alpha]))
        .collect();
    let src = Plane::new(&image, 1024);

    for (convert, in_place, expected) in [
        (
            xmf_xpp::multiply_alpha as fn(Plane<'_, u8>, &mut PlaneMut<'_, u8>, Size) -> support::Checked,
            xmf_xpp::multiply_alpha_in_place as fn(&mut PlaneMut<'_, u8>, Size) -> support::Checked,
            scalar::multiply_alpha as fn(Plane<'_, u8>, &mut PlaneMut<'_, u8>, Size) -> support::Checked,
        ),
        (
            xmf_xpp::unmultiply_alpha,
            xmf_xpp::unmultiply_alpha_in_place,
            scalar::unmultiply_alpha,
        ),
    ] {
        let (mut separate, mut replaced) = (vec![0; image.len()], image.clone());
        let mut result = vec![0; image.len()];
        convert(src, &mut PlaneMut::new(&mut separate, 1024), size).expect("valid planes");
        in_place(&mut PlaneMut::new(&mut replaced, 1024), size).expect("valid plane");
        expected(src, &mut PlaneMut::new(&mut result, 1024), size).expect("valid planes");
        assert!(separate == result);
        assert!(replaced == result);
    }
}

#[test]
fn planes_from_bgra_match() {
    check_split(cases(), Chroma::Full, xmf_xpp::bgra_to_a710, scalar::bgra_to_a710);
    check_split(cases(), Chroma::Full, xmf_xpp::bgra_to_ycocg, scalar::bgra_to_ycocg);
    check_split(
        cases(),
        Chroma::Half,
        xmf_xpp::bgra_to_ycocg420,
        scalar::bgra_to_ycocg420,
    );
}

#[test]
fn bgra_from_planes_matches() {
    // Small values, then all values.
    let keep = |_: &mut Noise, _: &mut [i16]| {};
    let use_all_values = |noise: &mut Noise, plane: &mut [i16]| plane.copy_from_slice(&noise.words(plane.len()));
    for edit in [keep as fn(&mut Noise, &mut [i16]), use_all_values] {
        check_join(cases(), Chroma::Full, edit, xmf_xpp::a710_to_bgra, scalar::a710_to_bgra);
        check_join(
            cases(),
            Chroma::Full,
            edit,
            xmf_xpp::ycocg_to_bgra,
            scalar::ycocg_to_bgra,
        );
    }
    check_join(
        cases(),
        Chroma::Half,
        |_, _| {},
        xmf_xpp::ycocg420_to_bgra,
        scalar::ycocg420_to_bgra,
    );
}

/// All combinations of the values where 16-bit arithmetic could go wrong.
#[test]
fn extreme_planes_match() {
    let centers = [
        -32768, -32640, -16384, -8192, -384, -256, -128, 0, 128, 256, 384, 8192, 16384, 32640, 32767,
    ];
    let mut values: Vec<i16> = centers
        .iter()
        .flat_map(|center| [center - 1, *center, center + 1])
        .filter_map(|value: i32| i16::try_from(value).ok())
        .collect();
    values.dedup();

    let count = values.len();
    let size = Size {
        width: count * count,
        height: count,
    };
    let stride = isize::try_from(size.width).expect("small test sizes");
    let plane = |value: &dyn Fn(usize) -> usize| -> Vec<i16> {
        let len = size.width * size.height;
        (0..len).map(|index| values[value(index) % count]).collect()
    };
    let planes = [
        plane(&|index| index),
        plane(&|index| index / count),
        plane(&|index| index / count / count),
    ];
    let src = refs(&planes).map(|plane| Plane::new(plane, stride));

    let (mut actual, mut expected) = (vec![0; count.pow(3) * 4], vec![0; count.pow(3) * 4]);
    xmf_xpp::ycocg_to_bgra(src, &mut PlaneMut::new(&mut actual, stride * 4), size).expect("valid planes");
    scalar::ycocg_to_bgra(src, &mut PlaneMut::new(&mut expected, stride * 4), size).expect("valid planes");
    assert!(actual == expected, "YCoCg");
    xmf_xpp::a710_to_bgra(src, &mut PlaneMut::new(&mut actual, stride * 4), size).expect("valid planes");
    scalar::a710_to_bgra(src, &mut PlaneMut::new(&mut expected, stride * 4), size).expect("valid planes");
    assert!(actual == expected, "A710");
}

#[test]
fn math_matches() {
    let all: Vec<i16> = (i16::MIN..=i16::MAX).collect();
    for factor in [-32768, -256, -3, -1, 0, 1, 2, 7, 255, 32767] {
        let low_word = |value: i32| i16::from_le_bytes([value.to_le_bytes()[0], value.to_le_bytes()[1]]);
        let expect = |operation: &dyn Fn(i32) -> i32| -> Vec<i16> {
            all.iter().map(|value| low_word(operation(i32::from(*value)))).collect()
        };

        let mut values = all.clone();
        xmf_xpp::mul_c(&mut values, factor);
        assert!(values == expect(&|value| value * i32::from(factor)), "times {factor}");

        if let Some(divisor) = NonZeroI16::new(factor) {
            let mut values = all.clone();
            xmf_xpp::div_c(&mut values, divisor);
            assert!(values == expect(&|value| value / i32::from(factor)), "by {factor}");
        }
    }
}

/// Hand-computed answers, to not depend only on the plain versions.
#[test]
fn known_answers() {
    let size = Size { width: 2, height: 2 };
    // Red, green, blue and white.
    let bgra = [0, 0, 255, 9, 0, 255, 0, 9, 255, 0, 0, 9, 255, 255, 255, 9];
    let src = Plane::new(&bgra, 8);
    let mut opaque = bgra;
    opaque.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = 255);

    let (mut y, mut second, mut third, mut back) = ([0; 4], [0; 4], [0; 4], [0; 16]);
    let mut planes = [&mut y, &mut second, &mut third].map(|plane| PlaneMut::new(plane.as_mut_slice(), 2));
    xmf_xpp::bgra_to_ycocg(src, &mut planes, size).expect("valid planes");
    assert_eq!(
        (y, second, third),
        ([-65, -1, -65, 127], [255, 0, -255, 0], [-127, 255, -127, 0])
    );
    let planes = [&y, &second, &third].map(|plane| Plane::new(plane.as_slice(), 2));
    xmf_xpp::ycocg_to_bgra(planes, &mut PlaneMut::new(&mut back, 8), size).expect("valid planes");
    assert_eq!(back, opaque);

    let mut planes = [&mut y, &mut second, &mut third].map(|plane| PlaneMut::new(plane.as_mut_slice(), 2));
    xmf_xpp::bgra_to_a710(src, &mut planes, size).expect("valid planes");
    assert_eq!(
        (y, second, third),
        ([-65, -1, -65, 127], [-127, -127, 255, 0], [255, -255, 0, 0])
    );
    let planes = [&y, &second, &third].map(|plane| Plane::new(plane.as_slice(), 2));
    xmf_xpp::a710_to_bgra(planes, &mut PlaneMut::new(&mut back, 8), size).expect("valid planes");
    assert_eq!(back, opaque);

    let (mut y, mut co, mut cg) = ([0; 4], [0; 1], [0; 1]);
    let mut planes = [y.as_mut_slice(), &mut co, &mut cg].map(|plane| PlaneMut::new(plane, 2));
    xmf_xpp::bgra_to_ycocg420(src, &mut planes, size).expect("valid planes");
    assert_eq!((y, co, cg), ([63, 127, 63, 255], [128], [128]));
}

#[test]
fn the_rest_of_the_image_can_be_missing_or_flipped() {
    let bgra: Vec<u8> = (0..32).collect();
    let size = Size { width: 2, height: 2 };
    let mut dst = [0; 16];

    // Columns 2 and 3 of an image of 4x2 pixels, upside down.
    let src = Plane {
        data: &bgra,
        start: 24,
        stride: -16,
    };
    xmf_xpp::copy_rect(src, &mut PlaneMut::new(&mut dst, 8), size).expect("valid planes");
    assert_eq!(dst[..8], bgra[24..32]);
    assert_eq!(dst[8..], bgra[8..16]);
}

#[test]
fn compare8_can_go_past_the_edges() {
    let size = Size { width: 5, height: 5 };
    let (first, mut second) = ([0; 25], [0; 25]);
    second[24] = 1;
    let changed = xmf_xpp::compare8(Plane::new(&first, 5), Plane::new(&second, 5), size);
    let expected = Rect {
        x: 4,
        y: 4,
        width: 4,
        height: 4,
    };
    assert_eq!(changed, Ok(Some(expected)));
}

#[test]
fn bad_planes_are_refused() {
    let size = Size { width: 2, height: 3 };
    let src = [0; 24];
    let copy = |start, stride, len| {
        let mut dst = vec![0; len];
        let mut dst = PlaneMut {
            data: &mut dst,
            start,
            stride,
        };
        xmf_xpp::copy_rect(Plane::new(&src, 8), &mut dst, size)
    };
    let plane = PlaneName::Destination;
    let too_small = |stride| {
        Err(PlaneError::StrideTooSmall {
            plane,
            stride,
            required: 8,
        })
    };
    let out_of_bounds = |len| Err(PlaneError::OutOfBounds { plane, len });

    assert_eq!(copy(0, 8, 24), Ok(()));
    assert_eq!(copy(16, -8, 24), Ok(()));
    assert_eq!(copy(0, 7, 24), too_small(7));
    assert_eq!(copy(16, -7, 24), too_small(-7));
    assert_eq!(copy(0, 0, 24), too_small(0));
    assert_eq!(copy(0, 8, 23), out_of_bounds(23));
    assert_eq!(copy(1, 8, 24), out_of_bounds(24));
    assert_eq!(copy(15, -8, 24), out_of_bounds(24));
    assert_eq!(copy(17, -8, 24), out_of_bounds(24));

    // The stride is not used for a single row.
    let row = Size { width: 2, height: 1 };
    for stride in [0, 7, -7] {
        let mut dst = [1; 8];
        assert_eq!(
            xmf_xpp::copy_rect(Plane::new(&src[..8], stride), &mut PlaneMut::new(&mut dst, stride), row),
            Ok(()),
            "stride {stride}"
        );
        assert_eq!(dst, src[..8]);
    }

    let error = copy(0, 7, 24).expect_err("bad stride");
    assert_eq!(error.to_string(), "destination stride is 7, but a row needs 8");
    let error = copy(1, 8, 24).expect_err("bad start");
    assert_eq!(
        error.to_string(),
        "destination buffer has a length of 24, but the image does not fit in it"
    );
}

/// Whatever the arguments, functions do not panic, and those that fail do not write.
#[test]
fn random_arguments_are_safe() {
    let mut noise = Noise::new(6);
    let sizes = [
        0,
        1,
        2,
        3,
        5,
        9,
        17,
        1 << 30,
        usize::MAX / 4,
        usize::MAX / 2,
        usize::MAX,
    ];
    let strides = [0, 1, 2, 4, 8, 20, 36, 70, isize::MAX / 2, isize::MAX];
    let starts = [0, 0, 1, 8, 100, 300, 1023, 1024, usize::MAX / 2, usize::MAX];

    let mut accepted = 0;
    for _ in 0..200_000 {
        let size = Size {
            width: sizes[noise.below(sizes.len())],
            height: sizes[noise.below(sizes.len())],
        };
        let mut buffer = |len: usize| {
            let stride = strides[noise.below(strides.len())];
            Buffer {
                data: vec![1u8; len],
                start: starts[noise.below(starts.len())],
                stride: if noise.below(2) == 0 { stride } else { -stride },
            }
        };
        let to_words = |buffer: &Buffer<u8>| Buffer {
            data: vec![1i16; buffer.data.len()],
            start: buffer.start,
            stride: buffer.stride,
        };
        let (packed, other) = (buffer(1024), buffer(1000));
        let bytes = [buffer(1024), buffer(500), buffer(300)];
        let words = refs(&bytes).map(to_words);
        let mut results = Vec::new();

        let mut write_packed = |write: &dyn Fn(&mut PlaneMut<'_, u8>) -> support::Checked| {
            let mut dst = other.clone();
            let result = write(&mut dst.plane_mut());
            assert!(result.is_ok() || dst == other, "failed after writing");
            results.push(result.is_ok());
        };
        write_packed(&|dst| xmf_xpp::copy_rect(packed.plane(), dst, size));
        write_packed(&|dst| xmf_xpp::multiply_alpha(packed.plane(), dst, size));
        write_packed(&|dst| xmf_xpp::unmultiply_alpha(packed.plane(), dst, size));
        write_packed(&|dst| xmf_xpp::multiply_alpha_in_place(dst, size));
        write_packed(&|dst| xmf_xpp::unmultiply_alpha_in_place(dst, size));
        write_packed(&|dst| xmf_xpp::move_rect(dst.data, dst.stride, dst.start, packed.start, size));
        write_packed(&|dst| xmf_xpp::ycocg_to_bgra(refs(&words).map(Buffer::plane), dst, size));
        write_packed(&|dst| xmf_xpp::a710_to_bgra(refs(&words).map(Buffer::plane), dst, size));
        write_packed(&|dst| xmf_xpp::ycocg420_to_bgra(refs(&bytes).map(Buffer::plane), dst, size));

        let mut write_words = |write: &dyn Fn(&mut [PlaneMut<'_, i16>; 3]) -> support::Checked| {
            let mut dst = words.clone();
            let result = write(&mut muts(&mut dst).map(Buffer::plane_mut));
            assert!(result.is_ok() || dst == words, "failed after writing");
            results.push(result.is_ok());
        };
        write_words(&|dst| xmf_xpp::bgra_to_ycocg(packed.plane(), dst, size));
        write_words(&|dst| xmf_xpp::bgra_to_a710(packed.plane(), dst, size));

        let mut dst = bytes.clone();
        let result = xmf_xpp::bgra_to_ycocg420(packed.plane(), &mut muts(&mut dst).map(Buffer::plane_mut), size);
        assert!(result.is_ok() || dst == bytes, "failed after writing");
        results.push(result.is_ok());

        results.push(xmf_xpp::compare32(packed.plane(), other.plane(), size).is_ok());
        results.push(xmf_xpp::compare8(packed.plane(), other.plane(), size).is_ok());
        accepted += results
            .iter()
            .filter(|ok| **ok && size.width > 0 && size.height > 0)
            .count();
    }
    assert!(accepted > 1000, "only {accepted} calls had valid arguments");
}

/// All colors survive a conversion to the lossless formats and back.
#[test]
#[ignore = "slow in debug builds"]
fn all_colors_match() {
    let size = Size {
        width: 4096,
        height: 4096,
    };
    let bgra: Vec<u8> = (0..1u32 << 24)
        .flat_map(|color| (color | 0xFF00_0000).to_le_bytes())
        .collect();
    let src = Plane::new(&bgra, 4096 * 4);
    let mut back = vec![0; bgra.len()];

    type Split = fn(Plane<'_, u8>, &mut [PlaneMut<'_, i16>; 3], Size) -> support::Checked;
    type Join = fn([Plane<'_, i16>; 3], &mut PlaneMut<'_, u8>, Size) -> support::Checked;
    let formats: [(Split, Split, Join); 2] = [
        (xmf_xpp::bgra_to_ycocg, scalar::bgra_to_ycocg, xmf_xpp::ycocg_to_bgra),
        (xmf_xpp::bgra_to_a710, scalar::bgra_to_a710, xmf_xpp::a710_to_bgra),
    ];
    for (split, expected_split, join) in formats {
        let mut planes = [(); 3].map(|()| vec![0; 1 << 24]);
        let mut expected = planes.clone();
        let to_planes = |planes: &mut [Vec<i16>; 3], split: Split| {
            split(src, &mut muts(planes).map(|plane| PlaneMut::new(plane, 4096)), size).expect("valid planes");
        };
        to_planes(&mut planes, split);
        to_planes(&mut expected, expected_split);
        assert!(planes == expected);

        let planes = refs(&planes).map(|plane| Plane::new(plane, 4096));
        join(planes, &mut PlaneMut::new(&mut back, 4096 * 4), size).expect("valid planes");
        assert!(back == bgra);
    }
}

/// All combinations of Y, Co and Cg. The 256 values of Y are in 64 blocks.
#[test]
#[ignore = "slow in debug builds"]
fn all_ycocg420_values_match() {
    let size = Size {
        width: 8192,
        height: 2048,
    };
    let block = |x: usize, y: usize| y / 2 * 4096 + x / 2;
    let byte = |value: usize| u8::try_from(value % 256).expect("a byte");
    let luma: Vec<u8> = (0..2048)
        .flat_map(|y| (0..8192).map(move |x| byte(block(x, y) % 64 * 4 + y % 2 * 2 + x % 2)))
        .collect();
    let co: Vec<u8> = (0..1 << 22).map(|block| byte(block / 64)).collect();
    let cg: Vec<u8> = (0..1 << 22).map(|block| byte(block / 64 / 256)).collect();
    let src = [Plane::new(&luma, 8192), Plane::new(&co, 4096), Plane::new(&cg, 4096)];

    let (mut actual, mut expected) = (vec![0; 1 << 26], vec![0; 1 << 26]);
    xmf_xpp::ycocg420_to_bgra(src, &mut PlaneMut::new(&mut actual, 8192 * 4), size).expect("valid planes");
    scalar::ycocg420_to_bgra(src, &mut PlaneMut::new(&mut expected, 8192 * 4), size).expect("valid planes");
    assert!(actual == expected);
}
