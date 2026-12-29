//! Threads that stay alive between calls, and share the work of all of them.
//!
//! They start when a call first needs them, and sleep when there is nothing to do. A call never waits for a thread that has
//! not taken a part of its work yet: if all are busy, or none could start, the thread of the caller does everything.

use core::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{Builder, JoinHandle};

use self::library::Library;

/// Work of a call, which any number of threads can do together.
#[derive(Clone, Copy)]
struct Work {
    /// A closure of type `F`, borrowed from the caller.
    closure: *const (),
    /// Calls it. It must be [`call`] with the same `F`.
    call: unsafe fn(*const ()),
}

// SAFETY: `run` only makes it from a closure that is `Sync`.
unsafe impl Send for Work {}

/// Calls a closure of type `F`.
///
/// # Safety
///
/// `closure` must point to a living `F`.
unsafe fn call<F: Fn() + Sync>(closure: *const ()) {
    // SAFETY: Same contract.
    let closure = unsafe { &*closure.cast::<F>() };
    closure();
}

/// A call that needs help.
struct Job {
    id: u64,
    work: Work,
    /// How many more helpers can take it.
    places: usize,
    /// How many helpers have it now. The closure must live until there are none.
    helpers: usize,
    has_panicked: bool,
}

struct State {
    jobs: Vec<Job>,
    next_id: u64,
    threads: Vec<JoinHandle<()>>,
    /// Threads end when this is not the generation that they started in.
    generation: u64,
    /// Whether new threads can start.
    is_allowed: bool,
    /// Keeps the code of the threads in memory.
    library: Option<Library>,
}

/// Threads that help several callers.
pub(crate) struct Pool {
    state: Mutex<State>,
    /// There is a new job, or a new generation.
    wake: Condvar,
    /// The last helper of a job is done.
    done: Condvar,
}

impl Pool {
    /// There is no thread until [`run`](Self::run) needs one.
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                jobs: Vec::new(),
                next_id: 0,
                threads: Vec::new(),
                generation: 0,
                is_allowed: true,
                library: None,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
        }
    }

    /// Calls `work` on this thread, and at the same time on up to `helpers` others.
    ///
    /// Returns when all of these calls have. Panics if one of them does.
    pub(crate) fn run<F: Fn() + Sync>(&'static self, helpers: usize, work: F) {
        let job = SharedJob::new(self, helpers, &work);
        work();
        assert!(!job.finish(), "a thread of the pool panicked");
    }

    /// Lets the next call to [`run`](Self::run) start threads again.
    pub(crate) fn allow(&self) {
        self.lock().is_allowed = true;
    }

    /// Ends the threads, and waits for them. No other can start until [`allow`](Self::allow).
    ///
    /// The calls that are running finish their work without them.
    pub(crate) fn stop(&self) {
        let mut state = self.lock();
        state.is_allowed = false;
        state.generation += 1;
        let threads = mem::take(&mut state.threads);
        let library = state.library.take();
        drop(state);

        self.wake.notify_all();
        for thread in threads {
            // `help` catches the panics of the work, so this cannot fail.
            let _ = thread.join();
        }
        drop(library);
    }

    /// No code panics with the lock, so what it protects is always valid.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What each thread does.
    fn help(&self, generation: u64) {
        let mut state = self.lock();
        while state.generation == generation {
            let Some((id, work)) = state.take_job() else {
                state = self.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            drop(state);

            // SAFETY: `SharedJob::new` made both fields from the same closure. Its caller keeps it until no helper has the job.
            let result = panic::catch_unwind(AssertUnwindSafe(|| unsafe { (work.call)(work.closure) }));

            state = self.lock();
            let job = state.job(id);
            job.has_panicked |= result.is_err();
            job.helpers -= 1;
            if job.helpers == 0 {
                self.done.notify_all();
            }
        }
    }
}

/// A job that others can take, until this is dropped.
struct SharedJob {
    pool: &'static Pool,
    id: u64,
}

impl SharedJob {
    fn new<F: Fn() + Sync>(pool: &'static Pool, helpers: usize, work: &F) -> Self {
        let mut state = pool.lock();
        state.start_threads(pool, helpers);
        let id = state.next_id;
        state.next_id += 1;
        state.jobs.push(Job {
            id,
            work: Work {
                closure: (work as *const F).cast(),
                call: call::<F>,
            },
            places: helpers,
            helpers: 0,
            has_panicked: false,
        });
        drop(state);
        for _ in 0..helpers {
            pool.wake.notify_one();
        }
        Self { pool, id }
    }

    /// Waits for the helpers. Returns whether one of them panicked.
    fn finish(self) -> bool {
        let has_panicked = self.close();
        mem::forget(self);
        has_panicked
    }

    /// Lets no other helper take the job, waits for those that have it, and removes it.
    fn close(&self) -> bool {
        let mut state = self.pool.lock();
        state.job(self.id).places = 0;
        while state.job(self.id).helpers > 0 {
            state = self.pool.done.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        let has_panicked = state.job(self.id).has_panicked;
        state.jobs.retain(|job| job.id != self.id);
        has_panicked
    }
}

impl Drop for SharedJob {
    /// Also when the caller panics: the helpers use its closure.
    fn drop(&mut self) {
        self.close();
    }
}

impl State {
    /// The job of a call that is not finished.
    fn job(&mut self, id: u64) -> &mut Job {
        let job = self.jobs.iter_mut().find(|job| job.id == id);
        job.expect("only its caller removes it")
    }

    /// Makes sure that there are `count` threads, as far as the system allows it.
    fn start_threads(&mut self, pool: &'static Pool, count: usize) {
        if !self.is_allowed || self.threads.len() >= count {
            return;
        }
        if self.library.is_none() {
            self.library = Library::of_this_code();
        }
        let generation = self.generation;
        let start = |index| {
            let thread = Builder::new().name(format!("xpp-{index}"));
            thread.spawn(move || pool.help(generation)).ok()
        };
        let missing = self.threads.len()..count;
        self.threads.extend(missing.map_while(start));
    }

    /// Takes a place in the oldest job that has one.
    fn take_job(&mut self) -> Option<(u64, Work)> {
        let job = self.jobs.iter_mut().find(|job| job.places > 0)?;
        job.places -= 1;
        job.helpers += 1;
        Some((job.id, job.work))
    }
}

#[cfg(windows)]
mod library {
    use core::ffi::c_void;
    use core::ptr;

    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 4;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }

    /// A reference to the DLL or program that contains this code, which stays in memory until this is dropped.
    ///
    /// Otherwise the program would crash if it unloads a DLL whose threads are still there.
    pub(super) struct Library(*mut c_void);

    // SAFETY: Any thread can release the reference.
    unsafe impl Send for Library {}

    impl Library {
        pub(super) fn of_this_code() -> Option<Self> {
            static INSIDE: u8 = 0;

            let mut module = ptr::null_mut();
            // SAFETY: The address is inside of this library, and the result is writable.
            let is_found = unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                    ptr::addr_of!(INSIDE).cast(),
                    &mut module,
                )
            };
            (is_found != 0).then_some(Self(module))
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: This is the reference of `of_this_code`. The code that is running now has another one, of its caller.
            unsafe { FreeLibrary(self.0) };
        }
    }
}

#[cfg(not(windows))]
mod library {
    /// Nothing keeps the code in memory: the program must end the threads before it unloads the library.
    pub(super) struct Library;

    impl Library {
        pub(super) fn of_this_code() -> Option<Self> {
            Some(Self)
        }
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Barrier;
    use std::thread;

    use super::*;

    /// A pool for one test. It is never freed, because its threads can use it until the end.
    fn new_pool() -> &'static Pool {
        Box::leak(Box::new(Pool::new()))
    }

    /// Does `count` pieces of work with helpers, and checks that each one is done once.
    fn count_to(pool: &'static Pool, count: usize, helpers: usize) {
        let next = AtomicUsize::new(0);
        let done: Vec<_> = (0..count).map(|_| AtomicUsize::new(0)).collect();
        pool.run(helpers, || {
            while let Some(piece) = done.get(next.fetch_add(1, Ordering::Relaxed)) {
                piece.fetch_add(1, Ordering::Relaxed);
            }
        });
        assert!(done.iter().all(|piece| piece.load(Ordering::Relaxed) == 1));
    }

    #[test]
    fn helpers_work_at_the_same_time_and_are_kept() {
        let pool = new_pool();
        for _ in 0..3 {
            // Without 3 helpers at the same time, this would never return.
            let barrier = Barrier::new(4);
            pool.run(3, || {
                barrier.wait();
            });
        }
        pool.stop();
        assert!(pool.lock().threads.is_empty());
        pool.allow();
        let barrier = Barrier::new(4);
        pool.run(3, || {
            barrier.wait();
        });
        assert_eq!(pool.lock().threads.len(), 3);
    }

    #[test]
    fn many_callers_share_the_helpers_while_they_stop_and_start() {
        let pool = new_pool();
        thread::scope(|scope| {
            let callers: Vec<_> = (0..8)
                .map(|caller| {
                    scope.spawn(move || {
                        for round in 0..2000 {
                            count_to(pool, round % 50, caller);
                        }
                    })
                })
                .collect();
            while callers.iter().any(|caller| !caller.is_finished()) {
                pool.stop();
                pool.allow();
                thread::yield_now();
            }
        });
        assert!(pool.lock().jobs.is_empty());
    }

    #[test]
    fn nothing_waits_for_threads_that_cannot_start() {
        let pool = new_pool();
        pool.stop();
        count_to(pool, 100, 7);
        assert!(pool.lock().threads.is_empty());
    }

    #[test]
    fn a_panic_reaches_the_caller_after_all_have_finished() {
        let pool = new_pool();
        let caller = thread::current().id();
        for is_caller in [true, false] {
            let barrier = Barrier::new(3);
            let finished = AtomicUsize::new(0);
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                pool.run(2, || {
                    barrier.wait();
                    assert!((thread::current().id() == caller) != is_caller, "expected by the test");
                    finished.fetch_add(1, Ordering::Relaxed);
                });
            }));
            assert!(result.is_err());
            assert_eq!(finished.into_inner(), if is_caller { 2 } else { 1 });
            assert!(pool.lock().jobs.is_empty());
        }
        // The helpers are still there.
        count_to(pool, 100, 2);
    }

    #[test]
    fn work_can_ask_for_more_help() {
        let pool = new_pool();
        pool.run(3, || count_to(pool, 100, 3));
    }
}
