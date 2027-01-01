//! Runs each target for a short time, so that they keep working. `src/main.rs` runs them for longer.

use std::thread;

use xmf_av1 as _;
use xmf_bitstream as _;
use xmf_color as _;
use xmf_desktop as _;
use xmf_h264 as _;
use xmf_image as _;
use xmf_media as _;
use xmf_mp4 as _;
use xmf_opus as _;
use xmf_robustness::{Target, TARGETS};
use xmf_vorbis as _;
use xmf_vp8 as _;
use xmf_vp9 as _;
use xmf_webm as _;

/// Runs a check for all the targets at the same time, since those that encode pictures are slow.
fn for_each_target(check: impl Fn(&Target) + Sync) {
    thread::scope(|scope| {
        for target in &TARGETS {
            thread::Builder::new()
                .name(target.name.to_owned())
                .spawn_scoped(scope, || check(target))
                .expect("there are few threads");
        }
    });
}

#[test]
fn valid_inputs_pass() {
    for_each_target(|target| {
        assert!(!target.seeds().is_empty());
        target.seeds().iter().for_each(|seed| (target.run)(&seed.data));
    });
}

#[test]
fn damaged_inputs_pass() {
    for_each_target(|target| (0..15).for_each(|number| (target.run)(&target.input(0, number))));
}

#[test]
fn an_input_is_always_the_same() {
    for target in &TARGETS {
        assert_eq!(target.input(1, 2), target.input(1, 2));
        assert_ne!(target.input(1, 2), target.input(1, 3));
        assert_ne!(target.input(1, 2), target.input(2, 2));
    }
}
