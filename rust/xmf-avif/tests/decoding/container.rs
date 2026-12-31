//! What the boxes do with the frames of the test files.

use xmf_avif::{DecodeError, Decoder};

use crate::media::{decode, picture, pixel, File, Picture, GRAY, HEIGHT, I420, I420_10BIT, RGB, WIDTH};
use crate::muxer::{alpha, colors, crop, element, grid, mirror, rotation, size, Item, Muxer, Property};

/// An item with the frame of a file.
fn item(id: u32, file: &File, properties: &[Property]) -> Item {
    Item {
        id,
        kind: *b"av01",
        data: file.frame().to_vec(),
        properties: [&[size(WIDTH, HEIGHT)], properties].concat(),
    }
}

fn grid_item(id: u32, columns: u8, rows: u8, [width, height]: [u32; 2], properties: &[Property]) -> Item {
    Item {
        id,
        kind: *b"grid",
        data: grid(columns, rows, width, height),
        properties: [&[size(width, height)], properties].concat(),
    }
}

/// A picture with the transparency of another one.
fn transparent(properties: &[Property]) -> Muxer {
    Muxer {
        items: vec![
            item(1, &I420, properties),
            item(2, &GRAY, &[&[alpha()], properties].concat()),
        ],
        references: vec![(*b"auxl", 2, vec![1])],
        ..Muxer::default()
    }
}

fn expected(file: &File) -> Picture {
    decode(file.data).expect(file.name)
}

fn expected_transparent() -> Picture {
    let (color, alpha) = (expected(&I420), expected(&GRAY));
    picture(WIDTH, HEIGHT, |x, y| {
        let [blue, green, red, _] = pixel(&color, x, y);
        [blue, green, red, pixel(&alpha, x, y)[0]]
    })
}

/// Turns by a quarter, anticlockwise.
fn rotated(source: &Picture) -> Picture {
    picture(source.1, source.0, |x, y| pixel(source, source.0 - 1 - y, x))
}

fn mirrored(source: &Picture, axis: u8) -> Picture {
    picture(source.0, source.1, |x, y| match axis {
        0 => pixel(source, x, source.1 - 1 - y),
        _ => pixel(source, source.0 - 1 - x, y),
    })
}

#[test]
fn all_forms_of_the_boxes_are_read() {
    let expected = expected_transparent();
    for version in 0..=2 {
        for is_long in [false, true] {
            for is_split in [false, true] {
                let file = Muxer {
                    version,
                    is_long,
                    is_split,
                    ..transparent(&[])
                };
                assert!(
                    decode(&file.write()) == Ok(expected.clone()),
                    "{version} {is_long} {is_split}"
                );
            }
        }
    }
}

#[test]
fn pictures_are_cut_and_turned() {
    let original = expected_transparent();
    // The crop comes first, then the rotation, then the mirror.
    let part = picture(20, 30, |x, y| pixel(&original, x + 3, y + 25));
    for (is_cut, source) in [(false, original), (true, part)] {
        let mut source = source;
        for quarters in 0..4 {
            for axis in [None, Some(0), Some(1)] {
                let mut properties = Vec::new();
                if is_cut {
                    // The rest is 63 pixels wide, so that the middle would leave 31.5 pixels on the left.
                    properties.push(crop(20, 30, [6 - 63, 50 - 31]));
                }
                properties.push(rotation(quarters));
                properties.extend(axis.map(mirror));
                let expected = axis.map_or_else(|| source.clone(), |axis| mirrored(&source, axis));
                let result = decode(&transparent(&properties).write());
                assert!(result == Ok(expected), "{is_cut} {quarters} {axis:?}");
            }
            source = rotated(&source);
        }
    }
}

#[test]
fn grids_are_assembled() {
    // Frames of all the formats, which only this decoder accepts together.
    let files = [&I420, &RGB, &GRAY, &I420_10BIT];
    let cells = files.map(expected);
    // The last tiles are cut.
    let expected = picture(150, 100, |x, y| {
        let cell = &cells[(y / HEIGHT * 2 + x / WIDTH) as usize];
        pixel(cell, x % WIDTH, y % HEIGHT)
    });
    let tile = |(id, file): (u32, &&File)| item(id, file, &[]);
    let items = |properties: &[Property]| -> Vec<Item> {
        let grid = grid_item(1, 2, 2, [150, 100], properties);
        std::iter::once(grid).chain((10..).zip(&files).map(tile)).collect()
    };
    let references = vec![(*b"dimg", 1, vec![10, 11, 12, 13])];
    for version in 0..=2 {
        let file = Muxer {
            items: items(&[]),
            references: references.clone(),
            version,
            ..Muxer::default()
        };
        assert!(decode(&file.write()) == Ok(expected.clone()), "{version}");
    }

    let part = picture(100, 60, |x, y| pixel(&expected, x + 25, y + 20));
    let file = Muxer {
        items: items(&[crop(100, 60, [0, 0]), rotation(1), mirror(1)]),
        references: references.clone(),
        ..Muxer::default()
    };
    assert!(decode(&file.write()) == Ok(mirrored(&rotated(&part), 1)));

    // The transparency is a picture, a grid, or the one of each tile.
    let alpha_of = |x: u32, y: u32| pixel(&cells[2], x % WIDTH, y % HEIGHT)[0];
    let expected = picture(150, 100, |x, y| {
        let [blue, green, red, _] = pixel(&expected, x, y);
        [blue, green, red, alpha_of(x, y)]
    });
    let alpha_tiles = |properties: &[Property]| (20..24).map(|id| item(id, &GRAY, properties)).collect::<Vec<_>>();
    let mut file = Muxer {
        items: items(&[]),
        references: references.clone(),
        ..Muxer::default()
    };
    file.items.push(grid_item(2, 2, 2, [150, 100], &[alpha()]));
    file.items.extend(alpha_tiles(&[]));
    file.references.push((*b"dimg", 2, vec![20, 21, 22, 23]));
    file.references.push((*b"auxl", 2, vec![1]));
    assert!(decode(&file.write()) == Ok(expected.clone()));

    let mut file = Muxer {
        items: items(&[]),
        references,
        ..Muxer::default()
    };
    file.items.extend(alpha_tiles(&[alpha()]));
    file.references
        .extend((0..4).map(|index| (*b"auxl", 20 + index, vec![10 + index])));
    assert!(decode(&file.write()) == Ok(expected));

    // Some of the tiles do not have it.
    file.references.pop();
    assert!(Decoder::new(&file.write()).is_ok_and(|decoder| !decoder.has_alpha()));
}

#[test]
fn grids_must_be_complete() {
    let file = |columns, rows, size, tiles: u32| Muxer {
        items: vec![grid_item(1, columns, rows, size, &[]), item(2, &I420, &[])],
        references: vec![(*b"dimg", 1, vec![2; tiles as usize])],
        ..Muxer::default()
    };
    let is_corrupt = |file: Muxer| matches!(Decoder::new(&file.write()), Err(DecodeError::Corrupt(_)));
    assert!(decode(&file(2, 1, [84, 61], 2).write()).is_ok());
    assert!(is_corrupt(file(2, 1, [84, 61], 1)));
    assert!(is_corrupt(file(2, 1, [84, 61], 3)));
    // The tiles leave something empty, or one is not needed.
    assert!(is_corrupt(file(2, 1, [167, 61], 2)));
    assert!(is_corrupt(file(2, 1, [84, 62], 2)));
    assert!(is_corrupt(file(2, 1, [83, 61], 2)));

    let mut other_size = file(2, 1, [84, 61], 2);
    other_size.items[0].data = grid(2, 1, 85, 61);
    assert!(is_corrupt(other_size));
    let mut nothing = file(2, 1, [84, 61], 2);
    nothing.references.clear();
    assert!(is_corrupt(nothing));
    // A grid of itself.
    let mut endless = file(1, 1, [83, 61], 1);
    endless.references[0].2 = vec![1];
    assert!(Decoder::new(&endless.write()).is_err());
}

#[test]
fn colors_of_the_boxes_have_priority() {
    let file = |properties: &[Property]| {
        let file = Muxer {
            items: vec![item(1, &I420, properties)],
            ..Muxer::default()
        };
        decode(&file.write())
    };
    let expected = Ok(expected(&I420));
    assert!(file(&[]) == expected);
    assert!(file(&[colors(6, true)]) == expected);
    // An unknown matrix is the one of JPEG.
    assert!(file(&[colors(2, true)]) == expected);
    assert!(file(&[colors(1, true)]) != expected);
    assert!(file(&[colors(6, false)]) != expected);
    // Red, green and blue need planes of the same size.
    assert!(matches!(file(&[colors(0, true)]), Err(DecodeError::Corrupt(_))));
    assert!(matches!(file(&[colors(14, true)]), Err(DecodeError::Unsupported(_))));
}

#[test]
fn colors_are_divided_by_the_transparency() {
    let mut file = transparent(&[]);
    let straight = decode(&file.write()).expect("a transparent picture");
    file.references.push((*b"prem", 1, vec![2]));
    let expected = picture(WIDTH, HEIGHT, |x, y| {
        let mut pixel = pixel(&straight, x, y);
        let alpha = u32::from(pixel[3]);
        for color in &mut pixel[..3] {
            let value = (u32::from(*color) * 255 + alpha / 2).checked_div(alpha);
            *color = value.unwrap_or(0).min(255) as u8;
        }
        pixel
    });
    assert!(decode(&file.write()) == Ok(expected));
}

#[test]
fn unknown_parts_are_refused_when_they_matter() {
    let file = |change: &dyn Fn(&mut Muxer)| {
        let mut file = transparent(&[]);
        change(&mut file);
        decode(&file.write())
    };
    let unknown = |is_essential| (is_essential, element(*b"abcd", &[1]));
    let expected = expected_transparent();
    assert!(file(&|file| file.items[0].properties.push(unknown(false))) == Ok(expected));
    for result in [
        file(&|file| file.items[0].properties.push(unknown(true))),
        file(&|file| file.items[1].properties.push(unknown(true))),
        file(&|file| file.items[0].properties.push((true, element(*b"a1op", &[1])))),
        file(&|file| file.items[0].kind = *b"hvc1"),
    ] {
        assert!(matches!(result, Err(DecodeError::Unsupported(_))), "{result:?}");
    }
    for result in [
        file(&|file| file.items[0].properties.clear()),
        file(&|file| file.items[0].properties[0] = size(WIDTH, 0)),
        // The sizes of the frame, of the picture and of the transparency are the same ones.
        file(&|file| file.items[1].properties[0] = size(WIDTH, HEIGHT - 1)),
        file(&|file| {
            file.items
                .iter_mut()
                .for_each(|item| item.properties[0] = size(WIDTH - 1, HEIGHT))
        }),
        file(&|file| {
            file.items
                .iter_mut()
                .for_each(|item| item.properties[0] = size(WIDTH + 1, HEIGHT))
        }),
        file(&|file| file.items[1].id = 1),
        file(&|file| file.items[0].data.clear()),
    ] {
        assert!(matches!(result, Err(DecodeError::Corrupt(_))), "{result:?}");
    }
}

/// Such files must be refused without using memory for the picture.
#[test]
fn huge_pictures_without_data_are_errors() {
    let mut file = transparent(&[]);
    for item in &mut file.items {
        item.properties[0] = size(16384, 16384);
    }
    let file = file.write();
    let decoder = Decoder::new(&file).expect("the boxes are valid");
    assert_eq!((decoder.width(), decoder.height()), (16384, 16384));
    let mut pixels = vec![0; 16384 * 16384 * 4];
    assert!(matches!(
        decoder.decode(&mut pixels, 16384 * 4),
        Err(DecodeError::Corrupt(_))
    ));

    let file = Muxer {
        items: vec![item(1, &I420, &[size(u32::MAX, u32::MAX)])],
        ..Muxer::default()
    };
    assert!(matches!(Decoder::new(&file.write()), Err(DecodeError::Unsupported(_))));
}
