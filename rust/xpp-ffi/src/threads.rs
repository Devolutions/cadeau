//! How many threads a call can use, and whether they stay alive after it.

use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicU32, Ordering};
use std::{env, thread};

use crate::pool::Pool;

/// `XPP_THREADS_AUTO` in C.
pub const XPP_THREADS_AUTO: u32 = 0;

/// The most that [`Xpp_ThreadsSet`] accepts.
const MAX_THREADS: u32 = 256;

/// With the pool. More gain little, because the memory is the limit.
const AUTO_WITH_POOL: u32 = 8;

/// Without the pool, when each call starts its threads.
const AUTO_WITHOUT_POOL: u32 = 4;

/// The least that is worth waking a thread of the pool for.
const PIXELS_PER_THREAD: usize = 100_000;

/// Without the pool, starting the threads takes as long as what they gain for smaller images. 1920x1080 is above.
const PIXELS_WITHOUT_POOL: usize = 2_000_000;

/// Nobody asked for the setting yet, so the variable of the environment was not read.
const UNKNOWN: u32 = u32::MAX;

/// What the program asked for, which can be [`XPP_THREADS_AUTO`].
static THREADS: AtomicU32 = AtomicU32::new(UNKNOWN);

static POOL: Pool = Pool::new();

/// 1 with the pool, and 0 without it.
static HAS_POOL: AtomicU32 = AtomicU32::new(UNKNOWN);

/// Returns how many threads a call can use for a large image, with the one of the caller.
#[no_mangle]
pub extern "C" fn Xpp_ThreadsGet() -> u32 {
    match setting(&THREADS, "XPP_THREADS", XPP_THREADS_AUTO) {
        XPP_THREADS_AUTO if Xpp_ThreadPoolGet() => cores().min(AUTO_WITH_POOL),
        XPP_THREADS_AUTO => cores().min(AUTO_WITHOUT_POOL),
        threads => threads,
    }
}

/// Changes how many threads the next calls can use, and returns what [`Xpp_ThreadsGet`] does.
///
/// With 1, the functions only use the thread of the caller. With [`XPP_THREADS_AUTO`], the library chooses.
#[no_mangle]
pub extern "C" fn Xpp_ThreadsSet(count: u32) -> u32 {
    THREADS.store(count.min(MAX_THREADS), Ordering::Relaxed);
    Xpp_ThreadsGet()
}

/// Returns whether the threads stay alive after a call, for the next ones.
#[no_mangle]
pub extern "C" fn Xpp_ThreadPoolGet() -> bool {
    setting(&HAS_POOL, "XPP_THREAD_POOL", 1) != 0
}

/// Changes whether the threads stay alive after a call. Otherwise, each call starts its own threads and ends them.
///
/// `false` also ends the threads of the pool, and waits for them. Do this before the end of a program that checks for leaks, or
/// before unloading a library that contains this code on systems other than Windows. `DllMain` must not do it.
#[no_mangle]
pub extern "C" fn Xpp_ThreadPoolSet(is_enabled: bool) {
    HAS_POOL.store(is_enabled.into(), Ordering::Relaxed);
    if is_enabled {
        POOL.allow();
    } else {
        POOL.stop();
    }
}

/// Returns a setting, which comes from the environment until the program changes it.
fn setting(value: &AtomicU32, variable: &str, default: u32) -> u32 {
    let current = value.load(Ordering::Relaxed);
    if current != UNKNOWN {
        return current;
    }
    let text = env::var(variable).ok();
    let initial = text.and_then(|text| text.trim().parse().ok()).unwrap_or(default);
    let initial = initial.min(MAX_THREADS);
    match value.compare_exchange(UNKNOWN, initial, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => initial,
        // Another thread was faster.
        Err(current) => current,
    }
}

/// How many threads can run at the same time. Asked once, because this can read files.
fn cores() -> u32 {
    static CORES: AtomicU32 = AtomicU32::new(0);

    let cores = CORES.load(Ordering::Relaxed);
    if cores != 0 {
        return cores;
    }
    let cores = thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let cores = u32::try_from(cores).unwrap_or(MAX_THREADS);
    CORES.store(cores, Ordering::Relaxed);
    cores
}

/// How many threads to use for an image of this size.
pub(crate) fn count_for(pixels: usize) -> usize {
    let is_worth = if Xpp_ThreadPoolGet() {
        pixels / PIXELS_PER_THREAD
    } else if pixels < PIXELS_WITHOUT_POOL {
        1
    } else {
        usize::MAX
    };
    let limit = usize::try_from(Xpp_ThreadsGet()).unwrap_or(usize::MAX);
    is_worth.clamp(1, limit)
}

/// Calls `work` on this thread, and at the same time on up to `threads - 1` others.
pub(crate) fn run_on(threads: usize, work: impl Fn() + Sync) {
    if Xpp_ThreadPoolGet() {
        return POOL.run(threads - 1, work);
    }
    thread::scope(|scope| {
        for _ in 1..threads {
            // Without another thread, the others do its parts.
            if thread::Builder::new().spawn_scoped(scope, &work).is_err() {
                break;
            }
        }
        work();
    });
}
