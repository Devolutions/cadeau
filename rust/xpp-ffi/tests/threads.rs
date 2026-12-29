//! Checks the settings of the threads, which belong to the whole process. So this file has a single test.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use std::{env, thread};

use support::{call_compare, call_join, call_split, Direction, Layout, Memory, Noise, RUST};
use xpp_ffi::*;

const SIZE: (u32, u32) = (2021, 1093);

/// Calls functions that use threads, and returns what they wrote.
fn convert() -> (Memory, XppStatus, XppRect) {
    let (width, height) = (2021, 1093);
    let mut layout = Layout::new();
    let mut place = |pixel: usize| layout.place(width * pixel, height, 0, Direction::Down);
    let (first, second, planes) = (place(4), place(4), [place(2), place(2), place(2)]);
    let mut memory = Memory::noise(&mut Noise::new(1), layout.len());
    let status = call_split(RUST.bgra_to_ycocg, &mut memory, first, planes, SIZE);
    assert_eq!(status, XPP_SUCCESS);
    let status = call_join(RUST.ycocg_to_bgra, &mut memory, planes, second, SIZE);
    assert_eq!(status, XPP_SUCCESS);

    // The only change, apart from the alpha.
    let row = second.row(700);
    memory.set_byte(row + 4000, !memory.byte(row + 4000));
    for y in 0..height {
        for x in 0..width {
            let alpha = memory.byte(first.row(y) + x * 4 + 3);
            memory.set_byte(second.row(y) + x * 4 + 3, alpha);
        }
    }
    let (status, rect) = call_compare(RUST.compare32, &mut memory, [first, second], (2021, 1093));
    (memory, status, rect)
}

#[test]
fn settings() {
    let cores = thread::available_parallelism().map_or(1, |cores| u32::try_from(cores.get()).expect("few cores"));

    // Read before the first use only.
    env::set_var("XPP_THREADS", " 3 ");
    env::set_var("XPP_THREAD_POOL", "0");
    assert_eq!((Xpp_ThreadsGet(), Xpp_ThreadPoolGet()), (3, false));
    env::set_var("XPP_THREADS", "5");
    env::set_var("XPP_THREAD_POOL", "1");
    assert_eq!((Xpp_ThreadsGet(), Xpp_ThreadPoolGet()), (3, false));

    assert_eq!(Xpp_ThreadsSet(XPP_THREADS_AUTO), cores.min(4));
    Xpp_ThreadPoolSet(true);
    assert!(Xpp_ThreadPoolGet());
    assert_eq!(Xpp_ThreadsGet(), cores.min(8));
    assert_eq!(Xpp_ThreadsSet(u32::MAX), 256);

    assert_eq!(Xpp_ThreadsSet(1), 1);
    let expected = convert();
    let rect = XppRect {
        left: 992,
        top: 688,
        right: 1008,
        bottom: 704,
    };
    assert_eq!((expected.1, expected.2), (1, rect));

    for (count, has_pool) in [(XPP_THREADS_AUTO, true), (20, true), (2, true), (20, false), (1, false)] {
        Xpp_ThreadsSet(count);
        Xpp_ThreadPoolSet(has_pool);
        // Several callers at the same time.
        thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| assert!(convert() == expected, "{count} threads, {has_pool}"));
            }
        });
    }
}
