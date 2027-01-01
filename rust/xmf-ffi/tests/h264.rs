//! Sends a screen through the C interface of H.264, as applications do. The behavior itself is tested in `xmf-desktop`.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)] // All the sizes are small.
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

#[allow(dead_code)] // The tests of `xmf-desktop` use the rest.
#[path = "../../xmf-desktop/tests/desktop/scenes.rs"]
mod scenes;

use core::ffi::c_int;
use core::mem::{size_of, zeroed};
use core::{iter, ptr, slice};
use std::fs;

use scenes::{Desktop, Scene, SCENES};
use xmf_desktop::{
    AuxiliaryPicture, Colors, EncodeOptions, Encoder, EncoderConfig, EntropyCoding, Joiner, MainChroma, Rect, Surface,
    View,
};
use xmf_ffi::*;

const ERROR_ARGUMENT: c_int = -1101;
const ERROR_DAMAGED: c_int = -1102;
const ERROR_UNSUPPORTED: c_int = -1103;
const ERROR_KEY_FRAME_NEEDED: c_int = -1104;

const SIZE: [usize; 2] = [301, 203];
const WIDTH: u32 = SIZE[0] as u32;
const HEIGHT: u32 = SIZE[1] as u32;
const STRIDE: usize = SIZE[0] * 4;
const MS: u64 = 1_000_000;
const COLORS: [Colors; 3] = [Colors::Yuv420, Colors::Yuv444, Colors::Yuv444V2];

fn config(colors: u32) -> XmfH264EncoderConfig {
    let mut config: XmfH264EncoderConfig = unsafe { zeroed() };
    config.struct_size = size_of::<XmfH264EncoderConfig>() as u32;
    (config.colors, config.width, config.height) = (colors, WIDTH, HEIGHT);
    config
}

fn options(changed: &[XmfArea], moved: &[XmfMovedArea]) -> XmfH264FrameOptions {
    XmfH264FrameOptions {
        struct_size: size_of::<XmfH264FrameOptions>() as u32,
        flags: 0,
        changed: changed.as_ptr(),
        changed_count: changed.len(),
        moved: moved.as_ptr(),
        moved_count: moved.len(),
    }
}

fn area(rect: Rect) -> XmfArea {
    let [x, y, width, height] = [rect.x, rect.y, rect.width, rect.height].map(|value| value as u32);
    XmfArea { x, y, width, height }
}

const ALL: XmfArea = XmfArea {
    x: 0,
    y: 0,
    width: WIDTH,
    height: HEIGHT,
};

fn empty_planes() -> XmfYuvPlanes {
    let mut planes: XmfYuvPlanes = unsafe { zeroed() };
    planes.struct_size = size_of::<XmfYuvPlanes>() as u32;
    planes
}

#[derive(Debug, PartialEq)]
struct Packet {
    picture: u32,
    is_key_frame: bool,
    quantizer: u32,
    data: Vec<u8>,
    areas: Vec<XmfArea>,
}

/// Frees what the test created.
struct Owned<T>(*mut T, unsafe extern "C" fn(*mut T));

impl<T> Owned<T> {
    fn new(object: *mut T, free: unsafe extern "C" fn(*mut T)) -> Self {
        assert!(!object.is_null());
        Self(object, free)
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) };
    }
}

fn new_encoder(config: &XmfH264EncoderConfig) -> Owned<XmfH264Encoder> {
    Owned::new(unsafe { XmfH264Encoder_New(config) }, XmfH264Encoder_Free)
}

fn new_decoder(codec: u32) -> Owned<XmfVideoDecoder> {
    let decoder = Owned::new(XmfVideoDecoder_New(codec, 1), XmfVideoDecoder_Free);
    assert_eq!(unsafe { XmfVideoDecoder_SetLowDelay(decoder.0, 1) }, 0);
    decoder
}

fn new_joiner(colors: u32) -> Owned<XmfH264Joiner> {
    Owned::new(XmfH264Joiner_New(colors, 0), XmfH264Joiner_Free)
}

fn next_packet(encoder: &Owned<XmfH264Encoder>) -> Option<Packet> {
    let mut packet: XmfH264Packet = unsafe { zeroed() };
    packet.struct_size = size_of::<XmfH264Packet>() as u32;
    match unsafe { XmfH264Encoder_NextPacket(encoder.0, &mut packet) } {
        0 => None,
        1 => Some(Packet {
            picture: packet.picture,
            is_key_frame: packet.is_key_frame == 1,
            quantizer: packet.quantizer,
            data: unsafe { slice::from_raw_parts(packet.data, packet.size) }.to_vec(),
            areas: if packet.area_count == 0 {
                assert!(packet.areas.is_null());
                Vec::new()
            } else {
                unsafe { slice::from_raw_parts(packet.areas, packet.area_count) }.to_vec()
            },
        }),
        error => panic!("{error}"),
    }
}

fn decode(decoder: &Owned<XmfVideoDecoder>, data: &[u8]) -> XmfVideoFrame {
    let mut frame: XmfVideoFrame = unsafe { zeroed() };
    frame.struct_size = size_of::<XmfVideoFrame>() as u32;
    unsafe {
        assert_eq!(XmfVideoDecoder_Decode(decoder.0, data.as_ptr(), data.len(), 0), 0);
        assert_eq!(XmfVideoDecoder_NextFrame(decoder.0, &mut frame), 1);
    }
    frame
}

fn draw(joiner: &Owned<XmfH264Joiner>, picture: u32, pixels: &mut [u8], areas: &[XmfArea]) -> c_int {
    assert_eq!(pixels.len(), STRIDE * SIZE[1]);
    let (pixels, count) = (pixels.as_mut_ptr(), areas.len());
    unsafe { XmfH264Joiner_ToBgra(joiner.0, picture, pixels, WIDTH, HEIGHT, STRIDE, areas.as_ptr(), count) }
}

const SECOND_PICTURE: [AuxiliaryPicture; 3] = [
    AuxiliaryPicture::Together,
    AuxiliaryPicture::WhenStill,
    AuxiliaryPicture::Never,
];

/// The settings change for each of the colors, so that all of them are compared.
fn same_settings(colors: u32) -> (XmfH264EncoderConfig, EncoderConfig) {
    let mut config = config(colors);
    let mut expected = EncoderConfig::new(SIZE[0], SIZE[1]);
    expected.colors = COLORS[colors as usize];
    expected.bitrate = None;
    match colors {
        0 => {
            config.cropping = 1;
            expected.cropping = true;
            (config.bitrate, config.frame_rate, config.max_frame_size) = (2_000_000, 20, 20_000);
            (expected.bitrate, expected.frame_rate, expected.max_frame_size) = (Some(2_000_000), 20.0, Some(20_000));
        }
        1 => {
            (config.min_quantizer, config.max_quantizer) = (28, 40);
            (expected.min_quantizer, expected.max_quantizer) = (28, 40);
            (config.threads, config.max_slice_size) = (2, 3000);
            (expected.threads, expected.max_slice_size) = (2, Some(3000));
        }
        _ => {
            (config.cabac, config.late_colors, config.max_areas) = (1, 1, 3);
            expected.entropy_coding = EntropyCoding::Cabac;
            expected.auxiliary_picture = AuxiliaryPicture::WhenStill;
            expected.max_areas = Some(3);
        }
    }
    (config, expected)
}

#[test]
fn the_result_is_the_same_as_in_rust() {
    for colors in 0..3 {
        let (config, expected) = same_settings(colors);
        let encoder = new_encoder(&config);
        let mut expected = Encoder::new(expected).unwrap();
        let decoder = new_decoder(10);
        let joiner = new_joiner(colors);
        // The expected one draws with one thread.
        assert_eq!(unsafe { XmfH264Joiner_SetThreads(joiner.0, colors * 2) }, 0);
        let mut expected_decoder = xmf_h264::Decoder::new(xmf_h264::DecoderConfig {
            low_delay: true,
            ..xmf_h264::DecoderConfig::default()
        });
        let mut expected_joiner = Joiner::new(COLORS[colors as usize], MainChroma::Detect);
        let mut pixels = vec![0; STRIDE * SIZE[1]];
        let mut expected_pixels = pixels.clone();
        let mut converted = pixels.clone();
        let (mut time, mut pictures) = (0u32, [0; 2]);
        for (i, scene) in SCENES.into_iter().enumerate() {
            let mut desktop = Desktop::new(scene, SIZE);
            // The first scene has the value of the config.
            if i > 0 {
                let second = i % SECOND_PICTURE.len();
                assert_eq!(unsafe { XmfH264Encoder_SetSecondPicture(encoder.0, second as u32) }, 0);
                expected.set_auxiliary_picture(SECOND_PICTURE[second]);
            }
            for step in 0..6 {
                time += 50;
                let is_still = step >= 4;
                if !is_still {
                    desktop.step();
                }
                let (changed, moved) = if is_still {
                    (&[][..], &[][..])
                } else {
                    (&desktop.changed[..], &desktop.moved[..])
                };
                let areas: Vec<XmfArea> = changed.iter().copied().map(area).collect();
                let hints = moved.iter().map(|hint| XmfMovedArea {
                    from_x: hint.from[0] as u32,
                    from_y: hint.from[1] as u32,
                    to: area(hint.to),
                });
                let hints: Vec<XmfMovedArea> = hints.collect();
                let mut options = options(&areas, &hints);
                let mut expected_options = EncodeOptions {
                    changed: Some(changed),
                    moved,
                    ..EncodeOptions::default()
                };
                // The screen is another one at the start of a scene.
                if step == 0 {
                    options.changed = ptr::null();
                    options.changed_count = 0;
                    expected_options.changed = None;
                }
                if step == 2 {
                    options.flags = if scene == Scene::Video { 2 } else { 0 };
                    expected_options.refresh = scene == Scene::Video;
                }
                let data = desktop.data.as_ptr();
                let result =
                    unsafe { XmfH264Encoder_EncodeBgra(encoder.0, data, STRIDE, u64::from(time) * MS + 999, &options) };
                assert_eq!(result, 0);
                expected
                    .encode(desktop.source(), time.into(), &expected_options)
                    .unwrap();
                while let Some(packet) = expected.next_packet() {
                    let actual = next_packet(&encoder).unwrap();
                    let areas: Vec<XmfArea> = packet.areas.iter().copied().map(area).collect();
                    let picture = u32::from(packet.view == View::Auxiliary);
                    assert_eq!(actual.data, packet.data, "{colors} {scene:?} {step}");
                    assert_eq!((&actual.areas, actual.picture), (&areas, picture));
                    assert_eq!(actual.quantizer, packet.quantizer.into());
                    assert_eq!(actual.is_key_frame, packet.is_key_frame);
                    pictures[picture as usize] += 1;

                    expected_decoder.decode(packet.data).unwrap();
                    let frame = expected_decoder.next_frame().unwrap();
                    expected_joiner.take_frame(packet.view, &frame);
                    let surface = Surface {
                        data: &mut expected_pixels,
                        stride: STRIDE,
                        width: SIZE[0],
                        height: SIZE[1],
                    };
                    expected_joiner.draw(packet.view, surface, packet.areas).unwrap();

                    decode(&decoder, &actual.data);
                    assert_eq!(unsafe { XmfH264Joiner_TakePicture(joiner.0, picture, decoder.0) }, 0);
                    assert_eq!(draw(&joiner, picture, &mut pixels, &areas), 0);
                    assert!(pixels == expected_pixels, "{colors} {scene:?} {step}");
                    if picture == 0 {
                        let (to, count) = (converted.as_mut_ptr(), areas.len());
                        let (width, height, stride) = (WIDTH, HEIGHT, STRIDE as u32);
                        let areas = areas.as_ptr();
                        let result =
                            unsafe { XmfVideoDecoder_ToBgraAreas(decoder.0, to, width, height, stride, areas, count) };
                        assert_eq!(result, 0);
                    }
                    if colors == 0 {
                        assert!(converted == pixels, "{scene:?} {step}");
                    }
                }
                assert_eq!(next_packet(&encoder), None);
                let is_complete = unsafe { XmfH264Encoder_IsComplete(encoder.0) };
                assert_eq!(is_complete, expected.is_complete().into());
            }
        }
        assert!(pictures[0] > 15 && (pictures[1] > 5) == (colors > 0), "{pictures:?}");
    }
}

/// An I420 picture as NV12.
struct Nv12(Vec<u8>, XmfYuvPlanes);

impl Nv12 {
    fn new(source: &XmfYuvPlanes) -> Self {
        let rows = |index: usize, width: u32, height: u32| {
            let (start, stride) = (source.planes[index], source.strides[index]);
            (0..height as usize)
                .flat_map(move |row| unsafe { slice::from_raw_parts(start.add(row * stride), width as usize) })
                .copied()
        };
        let (width, height) = (source.width.div_ceil(2), source.height.div_ceil(2));
        let mut samples: Vec<u8> = rows(0, source.width, source.height).collect();
        let luma = samples.len();
        let chroma = rows(1, width, height).zip(rows(2, width, height));
        samples.extend(chroma.flat_map(|(u, v)| [u, v]));
        let mut planes = *source;
        planes.format = 2;
        planes.planes = [samples.as_ptr(), samples[luma..].as_ptr(), ptr::null()];
        planes.strides = [source.width as usize, 2 * width as usize, 0];
        Self(samples, planes)
    }
}

/// The application decodes with something else, and encodes its own pictures.
#[test]
fn pictures_can_come_from_elsewhere() {
    for colors in 0..3 {
        let mut config = config(colors);
        config.cropping = u32::from(colors == 0);
        let encoder = new_encoder(&config);
        config.cropping = 0;
        let others = [new_encoder(&config), new_encoder(&config)];
        let decoder = new_decoder(10);
        let joiners = [0; 3].map(|_| new_joiner(colors));
        let mut screens = [0; 3].map(|_| vec![0; STRIDE * SIZE[1]]);
        let desktop = Desktop::new(Scene::Typing, SIZE);
        let data = desktop.data.as_ptr();
        assert_eq!(
            unsafe { XmfH264Encoder_EncodeBgra(encoder.0, data, STRIDE, 0, ptr::null()) },
            0
        );
        let [mut width, mut height] = [0; 2];
        unsafe {
            assert_eq!(XmfH264Encoder_GetPictureSize(encoder.0, &mut width, &mut height), 0);
            assert_eq!(
                XmfH264Encoder_GetPictureSize(encoder.0, ptr::null_mut(), ptr::null_mut()),
                0
            );
        }
        assert_eq!((width, height), (if colors == 2 { 320 } else { 304 }, 208));
        let mut count = 0;
        while let Some(packet) = next_packet(&encoder) {
            count += 1;
            let frame = decode(&decoder, &packet.data);
            // The colors of 4:2:0 are shared by two columns, so the odd size is rounded up.
            let visible = if colors == 0 { (302, 204) } else { (width, height) };
            assert_eq!((frame.width, frame.height), visible);
            let mut planes = empty_planes();
            assert_eq!(unsafe { XmfVideoDecoder_GetCodedPlanes(decoder.0, &mut planes) }, 0);
            assert_eq!((planes.width, planes.height, planes.format), (width, height, 1));
            assert_eq!(planes.planes[0], frame.planes[0], "the cropping is at the end");
            let nv12 = Nv12::new(&planes);
            assert!(!nv12.0.is_empty());
            unsafe {
                assert_eq!(XmfH264Joiner_TakePicture(joiners[0].0, packet.picture, decoder.0), 0);
                assert_eq!(XmfH264Joiner_SetPicture(joiners[1].0, packet.picture, &planes), 0);
                assert_eq!(XmfH264Joiner_SetPicture(joiners[2].0, packet.picture, &nv12.1), 0);
            }
            for (joiner, screen) in joiners.iter().zip(&mut screens) {
                assert_eq!(draw(joiner, packet.picture, screen, &packet.areas), 0);
            }
            assert!(screens[0] == screens[1] && screens[0] == screens[2]);

            let packets = [(&others[0], &planes), (&others[1], &nv12.1)].map(|(other, planes)| {
                let result = unsafe { XmfH264Encoder_EncodeYuv(other.0, packet.picture, planes, 0, ptr::null()) };
                assert_eq!(result, 0);
                next_packet(other).unwrap()
            });
            assert_eq!(packets[0], packets[1]);
            assert_eq!(packets[0].picture, packet.picture);
        }
        assert_eq!(count, if colors == 0 { 1 } else { 2 });
        let pixels = screens[0].chunks_exact(4).zip(desktop.data.chunks_exact(4));
        let wrong = pixels.filter(|(a, b)| (0..3).any(|channel| a[channel].abs_diff(b[channel]) > 60));
        let count = wrong.count();
        assert!((count > 1000) == (colors == 0), "{colors}: {count}");
    }
}

#[test]
fn wrong_settings_give_no_encoder() {
    let refused = |change: fn(&mut XmfH264EncoderConfig)| {
        let mut config = config(0);
        change(&mut config);
        assert!(unsafe { XmfH264Encoder_New(&config) }.is_null());
    };
    refused(|config| config.struct_size -= 1);
    refused(|config| config.struct_size = 0);
    refused(|config| config.width = 0);
    refused(|config| config.height = 0);
    refused(|config| config.width = u32::MAX);
    refused(|config| config.height = 1 << 16);
    refused(|config| config.colors = 3);
    refused(|config| (config.colors, config.cropping) = (1, 1));
    refused(|config| config.bitrate = 9999);
    refused(|config| config.bitrate = u32::MAX);
    refused(|config| config.frame_rate = 61);
    refused(|config| config.frame_rate = u32::MAX);
    refused(|config| config.min_quantizer = 11);
    refused(|config| config.min_quantizer = 256 + 20);
    refused(|config| config.max_quantizer = 52);
    refused(|config| (config.min_quantizer, config.max_quantizer) = (30, 29));
    refused(|config| config.max_frame_size = 999);
    refused(|config| config.max_slice_size = 999);
    unsafe {
        assert!(XmfH264Encoder_New(ptr::null()).is_null());
        XmfH264Encoder_Free(ptr::null_mut());
        assert!(XmfH264Joiner_New(3, 0).is_null() && XmfH264Joiner_New(0, 3).is_null());
        XmfH264Joiner_Free(ptr::null_mut());
    }
    // A later version can have more fields. The default of the lowest quality follows the best one.
    let mut config = config(0);
    config.struct_size += 8;
    config.min_quantizer = 50;
    drop(new_encoder(&config));
}

#[test]
fn wrong_arguments_change_nothing() {
    let encoder = new_encoder(&config(1));
    let pixels = vec![90; STRIDE * SIZE[1]];
    let (data, none) = (pixels.as_ptr(), ptr::null_mut());
    let good = options(&[ALL], &[]);
    let encode = |bgra, stride, options: &XmfH264FrameOptions| unsafe {
        XmfH264Encoder_EncodeBgra(encoder.0, bgra, stride, 0, options)
    };
    assert_eq!(encode(ptr::null(), STRIDE, &good), ERROR_ARGUMENT);
    for stride in [0, STRIDE - 1, usize::MAX] {
        assert_eq!(encode(data, stride, &good), ERROR_ARGUMENT);
    }
    let changes: [fn(&mut XmfH264FrameOptions); 5] = [
        |options| options.struct_size -= 1,
        |options| options.flags = 4,
        |options| options.changed = ptr::null(),
        |options| options.changed_count = usize::MAX,
        |options| (options.moved, options.moved_count) = (ptr::null(), 1),
    ];
    for change in changes {
        let mut options = good;
        change(&mut options);
        assert_eq!(encode(data, STRIDE, &options), ERROR_ARGUMENT);
    }
    unsafe {
        assert_eq!(XmfH264Encoder_EncodeBgra(none, data, STRIDE, 0, &good), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_SetRate(none, 0, 0, 0), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_SetRate(encoder.0, 1, 0, 0), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_SetQuality(none, 0, 0), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_SetQuality(encoder.0, 52, 0), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_SetSecondPicture(none, 0), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_SetSecondPicture(encoder.0, 3), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_IsComplete(none), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_IsComplete(encoder.0), 0);
        assert_eq!(
            XmfH264Encoder_GetPictureSize(none, ptr::null_mut(), ptr::null_mut()),
            ERROR_ARGUMENT
        );
        let mut packet: XmfH264Packet = zeroed();
        assert_eq!(XmfH264Encoder_NextPacket(encoder.0, &mut packet), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_NextPacket(encoder.0, ptr::null_mut()), ERROR_ARGUMENT);
        packet.struct_size = size_of::<XmfH264Packet>() as u32;
        assert_eq!(XmfH264Encoder_NextPacket(none, &mut packet), ERROR_ARGUMENT);
        assert_eq!(XmfH264Encoder_NextPacket(encoder.0, &mut packet), 0);
    }

    let mut planes = empty_planes();
    (planes.format, planes.width, planes.height) = (1, 304, 208);
    planes.planes = [data; 3];
    planes.strides = [304, 152, 152];
    let encode = |picture, planes: &XmfYuvPlanes| unsafe {
        XmfH264Encoder_EncodeYuv(encoder.0, picture, planes, 0, ptr::null())
    };
    let joiner = new_joiner(1);
    let set = |planes: &XmfYuvPlanes| unsafe { XmfH264Joiner_SetPicture(joiner.0, 0, planes) };
    assert_eq!(encode(1, &planes), ERROR_ARGUMENT, "there is no main picture");
    assert_eq!(encode(2, &planes), ERROR_ARGUMENT);
    let changes: [fn(&mut XmfYuvPlanes); 9] = [
        |planes| planes.struct_size -= 1,
        |planes| planes.format = 0,
        |planes| planes.format = 3,
        |planes| planes.width = 0,
        |planes| planes.height = 0,
        |planes| planes.height = u32::MAX,
        |planes| planes.planes[2] = ptr::null(),
        |planes| planes.strides[0] = 303,
        |planes| planes.strides[1] = 151,
    ];
    for change in changes {
        let mut planes = planes;
        change(&mut planes);
        assert_eq!(encode(0, &planes), ERROR_ARGUMENT);
        assert_eq!(set(&planes), ERROR_ARGUMENT);
    }
    let mut other_size = planes;
    other_size.width = 302;
    assert_eq!(encode(0, &other_size), ERROR_ARGUMENT);
    unsafe {
        assert_eq!(
            XmfH264Encoder_EncodeYuv(none, 0, &planes, 0, ptr::null()),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfH264Encoder_EncodeYuv(encoder.0, 0, ptr::null(), 0, ptr::null()),
            ERROR_ARGUMENT
        );
    }
    assert_eq!(next_packet(&encoder), None);
    assert_eq!(encode(0, &planes), 0);
    assert!(next_packet(&encoder).unwrap().is_key_frame);
}

#[test]
fn the_joiner_checks_its_arguments() {
    let joiner = new_joiner(1);
    let none = ptr::null_mut();
    let mut pixels = vec![7; STRIDE * SIZE[1]];
    assert_eq!(draw(&joiner, 0, &mut pixels, &[ALL]), ERROR_KEY_FRAME_NEEDED);
    assert_eq!(draw(&joiner, 2, &mut pixels, &[ALL]), ERROR_ARGUMENT);
    assert_eq!(unsafe { XmfH264Joiner_SetThreads(none, 1) }, ERROR_ARGUMENT);

    let encoder = new_encoder(&config(1));
    let desktop = Desktop::new(Scene::Typing, SIZE);
    let data = desktop.data.as_ptr();
    assert_eq!(
        unsafe { XmfH264Encoder_EncodeBgra(encoder.0, data, STRIDE, 0, ptr::null()) },
        0
    );
    let packet = next_packet(&encoder).unwrap();
    let decoder = new_decoder(10);
    let take = |picture, decoder| unsafe { XmfH264Joiner_TakePicture(joiner.0, picture, decoder) };
    assert_eq!(take(0, decoder.0), ERROR_ARGUMENT, "it has no picture yet");
    decode(&decoder, &packet.data);
    assert_eq!(take(2, decoder.0), ERROR_ARGUMENT);
    assert_eq!(take(0, ptr::null()), ERROR_ARGUMENT);
    assert_eq!(take(0, decoder.0), 0);
    assert_eq!(unsafe { XmfH264Joiner_TakePicture(none, 0, decoder.0) }, ERROR_ARGUMENT);
    assert_eq!(draw(&joiner, 1, &mut pixels, &[ALL]), ERROR_KEY_FRAME_NEEDED);

    // A second picture of another size.
    let mut planes = empty_planes();
    (planes.format, planes.width, planes.height) = (1, 16, 16);
    planes.planes = [data; 3];
    planes.strides = [16; 3];
    assert_eq!(unsafe { XmfH264Joiner_SetPicture(joiner.0, 1, &planes) }, 0);
    assert_eq!(unsafe { XmfH264Joiner_SetPicture(none, 1, &planes) }, ERROR_ARGUMENT);
    assert_eq!(draw(&joiner, 1, &mut pixels, &[ALL]), ERROR_DAMAGED);
    assert_eq!(draw(&joiner, 0, &mut pixels, &[ALL; 5]), ERROR_DAMAGED);

    let pointer = pixels.as_mut_ptr();
    let draw_with = |joiner, bgra, width, height, stride, areas, count| unsafe {
        XmfH264Joiner_ToBgra(joiner, 0, bgra, width, height, stride, areas, count)
    };
    for (joiner, bgra, width, height, stride, areas, count) in [
        (none, pointer, WIDTH, HEIGHT, STRIDE, &ALL as *const XmfArea, 1),
        (joiner.0, ptr::null_mut(), WIDTH, HEIGHT, STRIDE, &ALL, 1),
        (joiner.0, pointer, 0, HEIGHT, STRIDE, &ALL, 1),
        (joiner.0, pointer, WIDTH, 0, STRIDE, &ALL, 1),
        (joiner.0, pointer, WIDTH, HEIGHT, STRIDE - 1, &ALL, 1),
        (joiner.0, pointer, WIDTH, HEIGHT, usize::MAX, &ALL, 1),
        (joiner.0, pointer, WIDTH, HEIGHT, STRIDE, ptr::null(), 1),
        (joiner.0, pointer, WIDTH, HEIGHT, STRIDE, &ALL, usize::MAX),
    ] {
        assert_eq!(
            draw_with(joiner, bgra, width, height, stride, areas, count),
            ERROR_ARGUMENT
        );
    }
    assert_eq!(draw_with(joiner.0, pointer, WIDTH, HEIGHT, STRIDE, ptr::null(), 0), 0);
    assert!(pixels.iter().all(|value| *value == 7));
    // What is outside of the image is ignored.
    let outside = XmfArea {
        x: 290,
        y: 200,
        width: u32::MAX,
        height: u32::MAX,
    };
    assert_eq!(draw(&joiner, 0, &mut pixels, &[outside]), 0);
    let changed = pixels.chunks_exact(4).filter(|pixel| pixel[3] == 255).count();
    assert_eq!(changed, 11 * 3);
}

#[test]
fn the_new_functions_of_the_decoder_check_their_arguments() {
    let mut pixels = vec![7; STRIDE * SIZE[1]];
    let to = pixels.as_mut_ptr();
    let convert = |decoder, bgra, width, height, stride, areas, count| unsafe {
        XmfVideoDecoder_ToBgraAreas(decoder, bgra, width, height, stride, areas, count)
    };
    let (none, stride, all) = (ptr::null_mut(), STRIDE as u32, &ALL as *const XmfArea);
    let decoder = new_decoder(10);
    let mut planes = empty_planes();
    unsafe {
        assert_eq!(XmfVideoDecoder_SetLowDelay(none, 1), ERROR_ARGUMENT);
        assert_eq!(XmfVideoDecoder_GetCodedPlanes(none, &mut planes), ERROR_ARGUMENT);
        assert_eq!(
            XmfVideoDecoder_GetCodedPlanes(decoder.0, &mut planes),
            ERROR_ARGUMENT,
            "there is no picture yet"
        );
        assert_eq!(
            XmfVideoDecoder_GetCodedPlanes(decoder.0, ptr::null_mut()),
            ERROR_ARGUMENT
        );
        let vp9 = new_decoder(2);
        assert_eq!(XmfVideoDecoder_GetCodedPlanes(vp9.0, &mut planes), ERROR_UNSUPPORTED);
    }
    assert!(planes.planes[0].is_null());
    assert_eq!(convert(decoder.0, to, WIDTH, HEIGHT, stride, all, 1), ERROR_ARGUMENT);

    let encoder = new_encoder(&config(0));
    assert_eq!(
        unsafe { XmfH264Encoder_EncodeBgra(encoder.0, to, STRIDE, 0, ptr::null()) },
        0
    );
    decode(&decoder, &next_packet(&encoder).unwrap().data);
    planes.struct_size -= 1;
    assert_eq!(
        unsafe { XmfVideoDecoder_GetCodedPlanes(decoder.0, &mut planes) },
        ERROR_ARGUMENT
    );
    let five = [ALL; 5];
    for (decoder, bgra, width, height, stride, areas, count) in [
        (none, to, WIDTH, HEIGHT, stride, all, 1),
        (decoder.0, ptr::null_mut(), WIDTH, HEIGHT, stride, all, 1),
        (decoder.0, to, 0, HEIGHT, stride, all, 1),
        (decoder.0, to, WIDTH, 0, stride, all, 1),
        (decoder.0, to, WIDTH, HEIGHT, stride - 1, all, 1),
        (decoder.0, to, WIDTH, HEIGHT, stride, ptr::null(), 1),
        (decoder.0, to, WIDTH, HEIGHT, stride, five.as_ptr(), 5),
    ] {
        assert_eq!(
            convert(decoder, bgra, width, height, stride, areas, count),
            ERROR_ARGUMENT
        );
    }
    assert!(pixels.iter().all(|value| *value == 7));
    // An image that is smaller than the picture, and then a part of the other one.
    assert_eq!(convert(decoder.0, to, 10, 10, stride, all, 1), 0);
    let count = |pixels: &[u8]| pixels.chunks_exact(4).filter(|pixel| pixel[3] == 255).count();
    assert_eq!(count(&pixels), 100);
    let corner = XmfArea {
        x: 290,
        y: 200,
        width: u32::MAX,
        height: u32::MAX,
    };
    let outside = XmfArea {
        x: u32::MAX,
        y: u32::MAX,
        ..corner
    };
    let areas = [corner, outside];
    assert_eq!(convert(decoder.0, to, WIDTH, HEIGHT, stride, areas.as_ptr(), 2), 0);
    assert_eq!(count(&pixels), 100 + 11 * 3);
    // The decoder forgets its picture, as after a reset.
    assert_eq!(unsafe { XmfVideoDecoder_SetLowDelay(decoder.0, 0) }, 0);
    assert_eq!(convert(decoder.0, to, WIDTH, HEIGHT, stride, all, 1), ERROR_ARGUMENT);
}

/// The stream has pictures that come in another order than their packets.
#[test]
fn the_low_delay_can_be_turned_on_and_off() {
    let data = fs::read("../xmf-h264/tests/data/Cisco_Men_whisper_640x320_CABAC_Bframe_9.264").unwrap();
    let packets: Vec<_> = xmf_h264::access_units(&data).collect();
    let decoder = Owned::new(XmfVideoDecoder_New(10, 1), XmfVideoDecoder_Free);
    // Counts the pictures that each packet gives.
    let counts = || -> Vec<usize> {
        let count = |packet: &&[u8]| {
            let result = unsafe { XmfVideoDecoder_Decode(decoder.0, packet.as_ptr(), packet.len(), 0) };
            assert_eq!(result, 0);
            let mut frame: XmfVideoFrame = unsafe { zeroed() };
            frame.struct_size = size_of::<XmfVideoFrame>() as u32;
            iter::from_fn(|| (unsafe { XmfVideoDecoder_NextFrame(decoder.0, &mut frame) } == 1).then_some(())).count()
        };
        packets.iter().map(count).collect()
    };
    let usual = counts();
    assert!(usual.len() > 2 && usual[0] == 0);
    assert_eq!(unsafe { XmfVideoDecoder_SetLowDelay(decoder.0, 1) }, 0);
    assert!(counts().iter().all(|count| *count == 1));
    // It stays when the decoder starts again.
    assert_eq!(unsafe { XmfVideoDecoder_Reset(decoder.0) }, 0);
    assert!(counts().iter().all(|count| *count == 1));
    assert_eq!(unsafe { XmfVideoDecoder_SetLowDelay(decoder.0, 0) }, 0);
    assert_eq!(counts(), usual);
    assert_eq!(
        unsafe { XmfVideoDecoder_SetLowDelay(ptr::null_mut(), 1) },
        ERROR_ARGUMENT
    );
}
