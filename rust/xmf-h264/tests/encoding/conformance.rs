//! Compares the packets with those that openh264 gives, from their MD5.
//!
//! The test `reference::settings_of_the_md5_are_the_same` compares the encoder with openh264 for the same settings.

use std::fmt::Write as _;
use std::ops::Range;

use md5::{Digest, Md5};
use xmf_h264::{Complexity, Content, Encoder, EncoderConfig, EntropyCoding, FrameFlags, RateControl};

use crate::sequence::{picture, SCENES};

pub(crate) const FRAMES: usize = 35;

/// Whether this frame is forced to be a key frame.
pub(crate) fn is_forced(index: usize) -> bool {
    index % 37 == 31
}

/// Settings, with a name and the MD5 of the packets of all the scenes.
pub(crate) fn settings() -> Vec<(&'static str, &'static str, EncoderConfig)> {
    let new = |content, complexity, rate_control| {
        let mut config = EncoderConfig::new(160, 96);
        config.content = content;
        config.complexity = complexity;
        config.rate_control = rate_control;
        config.bitrate = 400_000;
        config
    };
    let mut settings = vec![
        (
            "camera, fast",
            "aa346907c2d2d550ae4ba8f6fab0b823",
            new(Content::Camera, Complexity::Low, RateControl::Quality),
        ),
        (
            "camera, best",
            "c3d50ce8dc8919262d5a988b2832cbca",
            new(Content::Camera, Complexity::High, RateControl::Bitrate),
        ),
        (
            "screen, fast",
            "a7abb7a1ca0e298aa65e16806b9bead6",
            new(Content::Screen, Complexity::Low, RateControl::Quality),
        ),
        (
            "screen, best",
            "a085fc0843cf0714b30c89d742790849",
            new(Content::Screen, Complexity::High, RateControl::Bitrate),
        ),
        (
            "camera, CABAC",
            "4f891b3bd90e496a72bf751105fe368c",
            new(Content::Camera, Complexity::Medium, RateControl::Constant),
        ),
        (
            "screen, CABAC",
            "3debf67d66402196ba6727ac301e85fd",
            new(Content::Screen, Complexity::Medium, RateControl::Timestamp),
        ),
        (
            "long term references",
            "243ead97ec47fdb247a94abdcf6b454e",
            new(Content::Screen, Complexity::Low, RateControl::Quality),
        ),
    ];
    for i in [4, 5] {
        settings[i].2.entropy_coding = EntropyCoding::Cabac;
        (settings[i].2.slices, settings[i].2.threads) = (3, 2);
    }
    settings[5].2.skip_frames = true;
    settings[6].2.long_term_references = true;
    settings
}

/// The settings are shared between a few tests, which run at the same time.
fn check(numbers: Range<usize>) {
    let mut differences = Vec::new();
    for (name, expected, config) in &settings()[numbers] {
        let mut hash = Md5::new();
        for scene in SCENES {
            let mut encoder = Encoder::new(config.clone()).expect("valid settings");
            for index in 0..FRAMES {
                let planes = picture(scene, [config.width as usize, config.height as usize], index);
                let image = planes.as_image(config.width, config.height);
                let mut flags = FrameFlags::default();
                flags.force_key_frame = is_forced(index);
                let packet = encoder.encode(&image, planes.time(config.frame_rate), flags);
                if let Some(packet) = packet.expect("the frame is not too large") {
                    hash.update(packet.data);
                }
            }
        }
        let md5 = hash.finalize().iter().fold(String::new(), |mut all, byte| {
            write!(all, "{byte:02x}").expect("a string has no limit");
            all
        });
        if md5 != *expected {
            differences.push(format!("{name}: {md5}"));
        }
    }
    assert!(differences.is_empty(), "{differences:#?}");
}

#[test]
fn camera_packets_are_those_of_openh264() {
    check(0..2);
}

#[test]
fn screen_packets_are_those_of_openh264() {
    check(2..4);
}

#[test]
fn cabac_packets_are_those_of_openh264() {
    check(4..6);
}

#[test]
fn long_term_packets_are_those_of_openh264() {
    check(6..7);
}
