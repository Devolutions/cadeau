//! Behavior of the encoder for remote desktops.

mod scenes;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use scenes::{Desktop, Scene};
use xmf_h264::{
    Area, AreaQuality, ConfigError, Decoder, DecoderConfig, DesktopConfig, DesktopEncoder, EncodeError, FrameOptions,
    Image, ImagePlane, MovedArea, View,
};
use {bytemuck as _, libloading as _, md5 as _, wide as _, xmf_mp4 as _, xmf_threads as _, xmf_vp9_avx2 as _}; // Used by the library and by other tests.

const SIZE: [usize; 2] = [640, 368];

fn image(desktop: &Desktop) -> Image<'_> {
    let [y, cb, cr] = &desktop.planes;
    let plane = |data, stride| ImagePlane { data, stride };
    let half = desktop.width / 2;
    let planes = [plane(y, desktop.width), plane(cb, half), plane(cr, half)];
    Image::new(to_u32(desktop.width), to_u32(desktop.height), planes).expect("the planes are large enough")
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).expect("the sizes are small")
}

fn area([left, top, width, height]: scenes::Area) -> Area {
    let [left, top, width, height] = [left, top, width, height].map(to_u32);
    Area {
        left,
        top,
        width,
        height,
    }
}

fn new_encoder(change: impl FnOnce(&mut DesktopConfig)) -> DesktopEncoder {
    let mut config = DesktopConfig::new(to_u32(SIZE[0]), to_u32(SIZE[1]));
    change(&mut config);
    DesktopEncoder::new(config).expect("valid settings")
}

/// Encodes an image, and returns the size of the packet or 0.
fn encode(encoder: &mut DesktopEncoder, desktop: &Desktop, time: i64, options: &FrameOptions<'_>) -> usize {
    let packet = encoder.encode(&image(desktop), time, options);
    packet
        .expect("the image is right")
        .map_or(0, |packet| packet.data.len())
}

/// Encodes the same image until nothing gets better.
fn complete(encoder: &mut DesktopEncoder, desktop: &Desktop, time: &mut i64) {
    for _ in 0..200 {
        *time += 100;
        if encode(encoder, desktop, *time, &FrameOptions::default()) == 0 && encoder.is_complete(Default::default()) {
            return;
        }
    }
    panic!("the picture is never complete");
}

#[test]
fn wrong_settings_are_refused() {
    let check = |change: fn(&mut DesktopConfig), expected| {
        let mut config = DesktopConfig::new(640, 480);
        change(&mut config);
        assert_eq!(DesktopEncoder::new(config).err(), Some(expected));
    };
    check(|config| config.width = 15, ConfigError::Size);
    check(|config| config.frame_rate = 0.5, ConfigError::FrameRate);
    check(|config| config.frame_rate = f32::NAN, ConfigError::FrameRate);
    check(|config| config.bitrate = 9_999, ConfigError::Bitrate);
    check(|config| config.bitrate = u32::MAX, ConfigError::Bitrate);
    check(|config| config.min_quantizer = 11, ConfigError::Quantizer);
    check(|config| config.min_quantizer = 45, ConfigError::Quantizer);
    check(|config| config.max_quantizer = 52, ConfigError::Quantizer);
    check(|config| config.max_slice_size = Some(999), ConfigError::PacketSize);
    check(|config| config.max_frame_size = Some(0), ConfigError::PacketSize);

    let mut encoder = new_encoder(|_| ());
    let before = encoder.config().clone();
    assert_eq!(encoder.set_rate(1, 30.0, None), Err(ConfigError::Bitrate));
    assert_eq!(encoder.set_quality(30, 20), Err(ConfigError::Quantizer));
    assert_eq!(encoder.config(), &before);
    let small = Desktop::new(Scene::Typing, [624, 368]);
    let result = encoder.encode(&image(&small), 0, &FrameOptions::default());
    assert_eq!(result.err(), Some(EncodeError::WrongSize));
}

#[test]
fn the_stream_tells_what_it_needs() {
    // The profile, the constraints and the level, after the start code and the type of the unit.
    let start = |size: [u32; 2], frame_rate, two_views, entropy_coding| {
        let mut config = DesktopConfig::new(size[0], size[1]);
        (config.frame_rate, config.two_views, config.entropy_coding) = (frame_rate, two_views, entropy_coding);
        let mut encoder = DesktopEncoder::new(config).expect("valid settings");
        let pixels = (size[0] * size[1]) as usize;
        let planes = [vec![90; pixels], vec![128; pixels / 4], vec![128; pixels / 4]];
        let plane = |i: usize| ImagePlane {
            data: &planes[i],
            stride: size[0] as usize / if i == 0 { 1 } else { 2 },
        };
        let image = Image::new(size[0], size[1], [0, 1, 2].map(plane)).expect("the planes are large enough");
        let packet = encoder.encode(&image, 0, &FrameOptions::default());
        let packet = packet
            .expect("the image is right")
            .expect("the first frame has a packet");
        assert_eq!(packet.data[..5], [0, 0, 0, 1, 0x67]);
        [packet.data[5], packet.data[6], packet.data[7]]
    };
    use xmf_h264::EntropyCoding::{Cabac, Cavlc};
    assert_eq!(start([1920, 1088], 30.0, false, Cavlc), [66, 0xC0, 40]);
    assert_eq!(start([1920, 1088], 30.0, true, Cabac), [77, 0x40, 42]);
    assert_eq!(start([3840, 2160], 30.0, false, Cavlc), [66, 0xC0, 51]);
    assert_eq!(start([3840, 2160], 60.0, false, Cabac), [77, 0x40, 52]);
    // Level 1b.
    assert_eq!(start([176, 144], 15.0, false, Cabac)[0], 77);
}

#[test]
fn a_letter_is_a_small_frame() {
    let mut encoder = new_encoder(|_| ());
    let mut desktop = Desktop::new(Scene::Typing, SIZE);
    let mut time = 0;
    complete(&mut encoder, &desktop, &mut time);
    for _ in 0..20 {
        desktop.step();
        let [left, top, width, height] = desktop.changed[0];
        let screen = image(&desktop);
        time += 33;
        let packet = encoder.encode(&screen, time, &FrameOptions::default());
        let packet = packet.expect("the image is right").expect("there is a letter");
        assert!(packet.data.len() < 400 && !packet.is_key_frame);
        // The areas have the letter, and not much more.
        let pixels: u32 = packet.changed.iter().map(|area| area.width * area.height).sum();
        assert!(pixels <= 16 * 16 * 25);
        let contains = |x: usize, y: usize| {
            packet.changed.iter().any(|area| {
                (area.left..area.left + area.width).contains(&to_u32(x))
                    && (area.top..area.top + area.height).contains(&to_u32(y))
            })
        };
        assert!(contains(left, top) || contains(left + width - 1, top + height - 1));
    }
}

#[test]
fn hints_can_be_wrong() {
    let mut encoder = new_encoder(|_| ());
    let mut desktop = Desktop::new(Scene::Video, SIZE);
    let mut time = 0;
    complete(&mut encoder, &desktop, &mut time);
    desktop.step();
    // The encoder does not look at what changed.
    let options = {
        let mut options = FrameOptions::default();
        options.changed = Some(&[]);
        options
    };
    assert_eq!(encode(&mut encoder, &desktop, time + 33, &options), 0);
    // It finds it without the hint.
    assert!(encode(&mut encoder, &desktop, time + 66, &FrameOptions::default()) > 1000);

    // These areas did not move and have no new content, or are outside the picture.
    desktop.step();
    let everything = area([0, 0, SIZE[0], SIZE[1]]);
    let far = Area {
        left: u32::MAX,
        ..everything
    };
    let moved = [[3, 5], [0, 2], [600, 300], [u32::MAX, u32::MAX]].map(|from| MovedArea { from, to: everything });
    let mut options = FrameOptions::default();
    options.moved = &moved;
    let new_content = [far, everything];
    options.new_content = &new_content;
    let mut decoder = Decoder::default();
    options.key_frame = true;
    for index in 0..3 {
        let screen = image(&desktop);
        let packet = encoder.encode(&screen, time + 100 + 33 * index, &options);
        let packet = packet.expect("the image is right").expect("the image changed");
        decoder.decode(packet.data).expect("the packet is valid");
        options.key_frame = false;
        desktop.step();
    }
}

#[test]
fn the_packets_tell_what_is_new() {
    let mut encoder = new_encoder(|config| (config.min_quantizer, config.bitrate) = (24, 0));
    let everything = area([0, 0, SIZE[0], SIZE[1]]);
    let samples = |areas: &[Area]| areas.iter().map(|area| area.width * area.height).sum::<u32>();
    for (scene, least, most) in [
        (Scene::NewScreen, 20, 100),
        (Scene::Typing, 0, 1),
        (Scene::Scrolling, 1, 99),
    ] {
        let mut desktop = Desktop::new(scene, SIZE);
        let mut options = FrameOptions::default();
        options.key_frame = true;
        let packet = encoder.encode(&image(&desktop), 0, &options);
        let packet = packet
            .expect("the image is right")
            .expect("the first frame has a packet");
        assert_eq!(packet.new_content, [everything]);
        desktop.step();
        let packet = encoder.encode(&image(&desktop), 33, &FrameOptions::default());
        let packet = packet.expect("the image is right").expect("the image changed");
        let share = 100 * samples(packet.new_content) / samples(&[everything]);
        assert!((least..=most).contains(&share), "{scene:?}: {share}%");
        assert!(samples(packet.new_content) <= samples(packet.changed));
    }
}

/// The hint is for content that the encoder does not recognize: smooth, but at other places.
#[test]
fn new_content_is_coded_without_a_search() {
    let encode_all = |with_hint: bool| {
        let mut encoder = new_encoder(|config| (config.min_quantizer, config.bitrate) = (24, 0));
        let mut desktop = Desktop::new(Scene::Video, SIZE);
        let mut decoder = Decoder::default();
        let changed = [area([0, 0, SIZE[0], SIZE[1]])];
        let mut options = FrameOptions::default();
        let mut sizes = Vec::new();
        for time in 0..3 {
            let screen = image(&desktop);
            let packet = encoder.encode(&screen, 33 * time, &options);
            let packet = packet.expect("the image is right").expect("the image changed");
            decoder.decode(packet.data).expect("the packet is valid");
            sizes.push(packet.data.len());
            desktop.step();
            if with_hint {
                options.new_content = &changed;
            }
        }
        sizes
    };
    let [without, with] = [false, true].map(encode_all);
    assert_eq!(without[0], with[0]);
    assert!(with[1] > without[1], "{with:?} {without:?}");
}

#[test]
fn a_moved_window_costs_little() {
    let encode_all = |with_hints: bool| {
        let mut encoder = new_encoder(|_| ());
        let mut desktop = Desktop::new(Scene::MovingWindow, SIZE);
        let mut time = 0;
        complete(&mut encoder, &desktop, &mut time);
        let mut size = 0;
        for _ in 0..10 {
            desktop.step();
            time += 33;
            let moved: Vec<_> = desktop
                .moved
                .iter()
                .map(|&(from, to)| MovedArea {
                    from: from.map(to_u32),
                    to: area(to),
                })
                .collect();
            let mut options = FrameOptions::default();
            if with_hints {
                options.moved = &moved;
            }
            size += encode(&mut encoder, &desktop, time, &options);
        }
        size
    };
    let [without, with] = [false, true].map(encode_all);
    assert!(with < 25_000 && without < 25_000, "{with} {without}");
}

#[test]
fn the_quality_can_be_fixed() {
    for threads in [1, 4] {
        let mut encoder = new_encoder(|config| {
            config.bitrate = 0;
            config.min_quantizer = 20;
            config.threads = threads;
        });
        for scene in scenes::SCENES {
            let mut desktop = Desktop::new(scene, SIZE);
            // The time does not count.
            for _ in 0..8 {
                desktop.step();
                let packet = encoder.encode(&image(&desktop), 0, &FrameOptions::default());
                if let Some(packet) = packet.expect("the frame is valid") {
                    assert!(
                        packet.is_complete && packet.quantizer <= 20,
                        "{scene:?} {}",
                        packet.quantizer
                    );
                }
            }
        }
        // A bitrate and back.
        encoder.set_rate(300_000, 30.0, None).expect("valid settings");
        let mut desktop = Desktop::new(Scene::NewScreen, SIZE);
        let size = encode(&mut encoder, &desktop, 0, &FrameOptions::default());
        assert!(size <= 300_000 / 64, "{size}");
        encoder.set_rate(0, 30.0, None).expect("valid settings");
        desktop.step();
        assert!(encode(&mut encoder, &desktop, 0, &FrameOptions::default()) > size);
        // What did not change since gets the best quality in a few frames.
        let mut count = 0;
        while !encoder.is_complete(View::Main) {
            encode(&mut encoder, &desktop, 0, &FrameOptions::default());
            count += 1;
            assert!(count <= 16);
        }
    }
}

#[test]
fn the_settings_can_change() {
    let mut encoder = new_encoder(|config| config.bitrate = 20_000_000);
    let mut desktop = Desktop::new(Scene::NewScreen, SIZE);
    let mut time = 0;
    let mut mean = |encoder: &mut DesktopEncoder| {
        let mut size = 0;
        for _ in 0..12 {
            desktop.step();
            time += 100;
            size += encode(encoder, &desktop, time, &FrameOptions::default());
        }
        size / 12
    };
    let first = mean(&mut encoder);
    encoder.set_rate(400_000, 10.0, Some(10_000)).expect("valid settings");
    let second = (mean(&mut encoder) + mean(&mut encoder)) / 2;
    assert!(
        24 * second <= 24 * 5_000 + 12_500 + 5_000 && 2 * second < first,
        "{first} {second}"
    );
    encoder.set_rate(20_000_000, 10.0, None).expect("valid settings");
    encoder.set_quality(36, 44).expect("valid settings");
    let third = mean(&mut encoder);
    assert!(4 * third < 3 * first, "{first} {third}");
}

/// An application that encodes until the image is complete must not do it forever.
#[test]
fn an_image_is_complete_after_other_settings() {
    let mut encoder = new_encoder(|_| ());
    let desktop = Desktop::new(Scene::Typing, SIZE);
    let mut time = 0;
    complete(&mut encoder, &desktop, &mut time);
    for quality in [18, 30] {
        encoder.set_quality(quality, 44).expect("valid settings");
    }
    assert_eq!(encode(&mut encoder, &desktop, time + 100, &FrameOptions::default()), 0);
    assert!(encoder.is_complete(View::Main));
}

#[test]
fn a_packet_can_change_nothing() {
    let mut encoder = new_encoder(|_| ());
    let desktop = Desktop::new(Scene::Typing, SIZE);
    let mut time = 0;
    complete(&mut encoder, &desktop, &mut time);
    let mut options = FrameOptions::default();
    options.always = true;
    let screen = image(&desktop);
    let packet = encoder.encode(&screen, time + 100, &options);
    let packet = packet.expect("the image is right").expect("there is always a packet");
    assert!(packet.data.len() < 50 && packet.changed.is_empty() && packet.is_complete && !packet.is_key_frame);
}

/// What the decoder does not have yet is listed, until it gets it.
#[test]
fn the_missing_parts_come_later() {
    let mut encoder = new_encoder(|config| {
        config.bitrate = 1_000_000;
        config.max_frame_size = Some(3000);
    });
    let pixels = |areas: Vec<Area>| areas.iter().map(|area| area.width * area.height).sum::<u32>();
    let all = to_u32(SIZE[0] * SIZE[1]);
    assert_eq!(pixels(encoder.missing(View::Main)), all);
    let desktop = Desktop::new(Scene::NewScreen, SIZE);
    encode(&mut encoder, &desktop, 0, &FrameOptions::default());
    let first = pixels(encoder.missing(View::Main));
    assert!(first > 0 && first < all, "{first}");
    complete(&mut encoder, &desktop, &mut 100);
    assert_eq!(pixels(encoder.missing(View::Main)), 0);
}

#[test]
fn the_cropping_can_be_ignored() {
    let desktop = Desktop::new(Scene::Typing, [630, 354]);
    let config = DesktopConfig::new(630, 354);
    let mut encoder = DesktopEncoder::new(config).expect("valid settings");
    let screen = image(&desktop);
    let packet = encoder.encode(&screen, 0, &FrameOptions::default());
    let packet = packet
        .expect("the image is right")
        .expect("the first frame has a packet");
    let mut decoder = Decoder::default();
    decoder.decode(packet.data).expect("the packet is valid");
    let frame = decoder.next_frame().expect("the frame does not wait");
    let sizes = |planes: [xmf_h264::Plane<'_>; 3]| planes.map(|plane| [plane.width(), plane.height()]);
    assert_eq!(sizes(frame.planes()), [[630, 354], [315, 177], [315, 177]]);
    assert_eq!(sizes(frame.coded_planes()), [[640, 368], [320, 184], [320, 184]]);
    for (coded, visible) in frame.coded_planes().iter().zip(frame.planes()) {
        for (coded, visible) in coded.rows().zip(visible.rows()) {
            assert!(coded.starts_with(visible));
        }
    }
}

#[test]
fn an_area_can_have_a_better_quality() {
    let error = |frame: &xmf_h264::Frame, desktop: &Desktop, [left, top, width, height]: scenes::Area| {
        let rows = desktop.planes[0].chunks_exact(desktop.width);
        let mut sum = 0;
        for (a, b) in frame.planes()[0].rows().zip(rows).skip(top).take(height) {
            let pairs = a.iter().zip(b).skip(left).take(width);
            sum += pairs.map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2)).sum::<u64>();
        }
        sum
    };
    let mut encoder = new_encoder(|config| (config.min_quantizer, config.max_quantizer) = (34, 34));
    let desktop = Desktop::new(Scene::Typing, SIZE);
    let mut options = FrameOptions::default();
    let [good, other] = [[64, 64, 160, 96], [64, 192, 160, 96]];
    let quality = [AreaQuality {
        area: area(good),
        quantizer_offset: -14,
    }];
    options.quality = &quality;
    let screen = image(&desktop);
    let packet = encoder.encode(&screen, 0, &options).expect("the image is right");
    let mut decoder = Decoder::new(DecoderConfig {
        low_delay: true,
        ..DecoderConfig::default()
    });
    let packet = packet.expect("the first frame has a packet");
    decoder.decode(packet.data).expect("the packet is valid");
    let frame = decoder.next_frame().expect("the frame does not wait");
    let errors = [good, other].map(|area| error(&frame, &desktop, area));
    assert!(4 * errors[0] < errors[1], "{errors:?}");
}
