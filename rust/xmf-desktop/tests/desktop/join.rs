//! Pictures of other decoders.

use xmf_desktop::{
    Colors, EncodeOptions, JoinError, Joiner, MainChroma, Picture, PictureFormat, Plane, Planes, Rect, Surface, View,
};
use xmf_h264::{Decoder, Frame};

use crate::scenes::{Desktop, Scene, PIXEL};
use crate::{new_encoder, COLORS};

const SIZE: [usize; 2] = [96, 64];

fn surface(pixels: &mut [u8], [width, height]: [usize; 2]) -> Surface<'_> {
    Surface {
        data: pixels,
        stride: width * PIXEL,
        width,
        height,
    }
}

/// The planes of a frame, without bytes between the rows.
fn samples(frame: &Frame, format: PictureFormat) -> Vec<u8> {
    let planes = frame.coded_planes();
    let [y, u, v] = planes.map(|plane| plane.rows().flatten().copied().collect::<Vec<_>>());
    let chroma: Vec<u8> = match format {
        PictureFormat::I420 => [u, v].concat(),
        PictureFormat::Nv12 => u.into_iter().zip(v).flat_map(|(u, v)| [u, v]).collect(),
    };
    [y, chroma].concat()
}

#[test]
fn another_decoder_gives_the_same() {
    for colors in COLORS {
        let mut encoder = new_encoder(colors, SIZE, |_| {});
        let mut desktop = Desktop::new(Scene::Video, SIZE);
        let mut decoder = Decoder::default();
        // Ours, and two others with each way to give a picture.
        let mut joiners = [(); 5].map(|()| Joiner::new(colors, MainChroma::Detect));
        let mut images = [(); 5].map(|()| vec![0; desktop.data.len()]);
        for time in 0..4 {
            desktop.step();
            encoder
                .encode(desktop.source(), time * 33, &EncodeOptions::default())
                .unwrap();
            while let Some(packet) = encoder.next_packet() {
                decoder.decode(packet.data).unwrap();
                let frame = decoder.next_frame().unwrap();
                joiners[0].take_frame(packet.view, &frame);
                let [width, height] = [frame.coded_planes()[0].width(), frame.coded_planes()[0].height()];
                let (width, height) = (width as usize, height as usize);
                for (i, format) in [PictureFormat::I420, PictureFormat::Nv12].into_iter().enumerate() {
                    let samples = samples(&frame, format);
                    let buffer = joiners[1 + 2 * i].start_picture(packet.view, format, width, height, width * height);
                    buffer.unwrap().copy_from_slice(&samples);

                    let (y, chroma) = samples.split_at(width * height);
                    let plane = |data, stride| Plane { data, stride };
                    let planes = match format {
                        PictureFormat::I420 => {
                            let (u, v) = chroma.split_at(chroma.len() / 2);
                            Planes::I420([plane(y, width), plane(u, width / 2), plane(v, width / 2)])
                        }
                        PictureFormat::Nv12 => Planes::Nv12([plane(y, width), plane(chroma, width)]),
                    };
                    let picture = Picture { planes, width, height };
                    joiners[2 + 2 * i].set_picture(packet.view, &picture).unwrap();
                }
                for (joiner, image) in joiners.iter_mut().zip(&mut images) {
                    joiner.draw(packet.view, surface(image, SIZE), packet.areas).unwrap();
                }
            }
            assert!(images.iter().all(|image| *image == images[0]), "{colors:?}");
        }
    }
}

#[test]
fn threads_draw_the_same() {
    // Enough pixels to share them.
    let size = [700, 420];
    for colors in COLORS {
        let mut encoder = new_encoder(colors, size, |config| config.threads = u32::MAX);
        let mut desktop = Desktop::new(Scene::Video, size);
        let mut decoder = Decoder::default();
        let mut joiners = [1, 3, u32::MAX].map(|threads| {
            let mut joiner = Joiner::new(colors, MainChroma::Detect);
            joiner.set_threads(threads);
            joiner.reset();
            joiner
        });
        let mut images = [(); 3].map(|()| vec![0; desktop.data.len()]);
        for time in 0..3 {
            desktop.step();
            let options = EncodeOptions::default();
            encoder.encode(desktop.source(), time * 33, &options).unwrap();
            while let Some(packet) = encoder.next_packet() {
                decoder.decode(packet.data).unwrap();
                let frame = decoder.next_frame().unwrap();
                for (joiner, image) in joiners.iter_mut().zip(&mut images) {
                    joiner.take_frame(packet.view, &frame);
                    joiner.draw(packet.view, surface(image, size), packet.areas).unwrap();
                }
            }
            assert!(images.iter().all(|image| *image == images[0]), "{colors:?}");
        }
    }
}

#[test]
fn wrong_pictures_draw_nothing() {
    let samples = [90; 96 * 80];
    let plane = |len: usize, stride| Plane {
        data: &samples[..len],
        stride,
    };
    let i420 = |width: usize, height: usize| Picture {
        planes: Planes::I420([
            plane(width * height, width),
            plane(width * height / 4, width / 2),
            plane(width * height / 4, width / 2),
        ]),
        width,
        height,
    };
    let nv12 = Picture {
        planes: Planes::Nv12([plane(96 * 64, 96), plane(96 * 32, 96)]),
        width: 96,
        height: 64,
    };
    let whole = [Rect {
        x: 0,
        y: 0,
        width: 96,
        height: 64,
    }];
    let mut pixels = vec![7; 96 * 64 * PIXEL];
    for colors in COLORS {
        let mut joiner = Joiner::new(colors, MainChroma::Detect);
        let missing = joiner.draw(View::Main, surface(&mut pixels, SIZE), &whole);
        assert_eq!(missing, Err(JoinError::MissingPicture));
        let mut short = i420(96, 64);
        short.height = 65;
        let mut narrow = i420(96, 64);
        narrow.width = 97;
        for wrong in [i420(0, 0), i420(96, 0), short, narrow] {
            let result = joiner.set_picture(View::Main, &wrong);
            assert_eq!(result, Err(JoinError::InvalidPicture));
        }
        for (width, height) in [(0, 5), (5, 0), (101, 10), (usize::MAX, 2)] {
            let format = PictureFormat::Nv12;
            assert!(joiner.start_picture(View::Main, format, width, height, 1000).is_none());
        }
        let odd = joiner.start_picture(View::Main, PictureFormat::Nv12, 5, 3, 1000);
        assert_eq!(odd.unwrap().len(), 15 + 12);

        joiner.set_picture(View::Main, &i420(96, 64)).unwrap();
        let missing = joiner.draw(View::Auxiliary, surface(&mut pixels, SIZE), &whole);
        let has_two = colors != Colors::Yuv420;
        let expected = if has_two {
            JoinError::MissingPicture
        } else {
            JoinError::DifferentPictures
        };
        assert_eq!(missing, Err(expected));
        for other in [i420(96, 48), i420(64, 64), nv12] {
            joiner.set_picture(View::Auxiliary, &other).unwrap();
            let result = joiner.draw(View::Auxiliary, surface(&mut pixels, SIZE), &whole);
            assert_eq!(result, Err(JoinError::DifferentPictures));
        }
        // The first layout needs the rows that a cropping hides.
        for view in [View::Main, View::Auxiliary] {
            joiner.set_picture(view, &i420(96, 62)).unwrap();
        }
        let cropped = joiner.draw(View::Auxiliary, surface(&mut pixels, SIZE), &[]);
        assert_eq!(cropped.is_ok(), colors == Colors::Yuv444V2);

        joiner.set_picture(View::Main, &i420(96, 64)).unwrap();
        for wrong in [
            Surface {
                data: &mut vec![0; 96 * 64 * PIXEL - 1],
                stride: 96 * PIXEL,
                width: 96,
                height: 64,
            },
            Surface {
                data: &mut vec![0; 9999],
                stride: 7,
                width: 2,
                height: 2,
            },
            Surface {
                data: &mut [],
                stride: usize::MAX,
                width: 1,
                height: usize::MAX,
            },
        ] {
            assert_eq!(joiner.draw(View::Main, wrong, &whole), Err(JoinError::InvalidSurface));
        }
        let many = [whole[0]; 5];
        let result = joiner.draw(View::Main, surface(&mut pixels, SIZE), &many);
        assert_eq!(result, Err(JoinError::TooManyAreas));
        assert!(pixels.iter().all(|&byte| byte == 7));
    }
}

#[test]
fn only_the_areas_are_drawn() {
    let samples = [200; 32 * 32];
    let plane = |stride| Plane { data: &samples, stride };
    let picture = Picture {
        planes: Planes::Nv12([plane(32), plane(32)]),
        width: 32,
        height: 32,
    };
    let mut joiner = Joiner::new(Colors::Yuv444V2, MainChroma::First);
    joiner.set_picture(View::Main, &picture).unwrap();
    joiner.set_picture(View::Auxiliary, &picture).unwrap();
    // The surface is larger than the picture, and the areas go over the edges.
    let size = [40, 20];
    let rect = |x, y, width, height| Rect { x, y, width, height };
    let areas = [
        rect(3, 5, 7, 3),
        rect(30, 15, usize::MAX, usize::MAX),
        rect(usize::MAX, 0, 2, 2),
        rect(5, 5, 0, 9),
    ];
    for view in [View::Main, View::Auxiliary] {
        let mut pixels = vec![7; 40 * 20 * PIXEL];
        joiner.draw(view, surface(&mut pixels, size), &areas).unwrap();
        for (i, pixel) in pixels.chunks_exact(PIXEL).enumerate() {
            let (x, y) = (i % 40, i / 40);
            let is_in = (3..10).contains(&x) && (5..8).contains(&y) || (30..32).contains(&x) && y >= 15;
            assert_eq!(pixel != [7; 4], is_in, "{x}, {y}");
            assert!(!is_in || pixel[3] == 255);
        }
    }
    joiner.reset();
    let mut pixels = vec![7; 40 * 20 * PIXEL];
    let result = joiner.draw(View::Main, surface(&mut pixels, size), &areas);
    assert_eq!(result, Err(JoinError::MissingPicture));
}
