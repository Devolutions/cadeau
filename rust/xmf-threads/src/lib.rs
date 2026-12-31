//! The threads of a decoder or an encoder, which stay between the frames.
//!
//! `PORTING.md` of `xmf-vp9` has the reasons for this design.

#![forbid(unsafe_code)]

use std::sync::{mpsc, OnceLock};
use std::thread::{self, JoinHandle};
use std::{io, mem, process};

use rayon_core::{ThreadBuilder, ThreadPool, ThreadPoolBuilder};

/// Up to `threads` threads, with the one that calls.
#[derive(Debug)]
pub struct Workers {
    threads: usize,
    /// Starts with the first work that can be shared. It has nothing if no thread could start.
    pool: OnceLock<Option<Pool>>,
}

#[derive(Debug)]
struct Pool {
    /// The process that has the threads: a copy of it that `fork` makes does not.
    process: u32,
    /// Always there, until this is dropped.
    pool: Option<ThreadPool>,
    threads: Vec<JoinHandle<()>>,
}

impl Workers {
    /// Prepares the threads, but starts none.
    #[must_use]
    pub fn new(threads: usize) -> Self {
        Self {
            threads,
            pool: OnceLock::new(),
        }
    }

    /// The number of threads, with the one that calls.
    #[must_use]
    #[inline]
    pub fn threads(&self) -> usize {
        self.threads
    }

    /// Runs `work` on the calling thread and on up to `threads - 1` other threads.
    ///
    /// `work` must split the work between its calls. It must not rely on the number of calls, since some of the threads
    /// may fail to start.
    pub fn run(&self, threads: usize, work: &(dyn Fn() + Sync)) {
        if threads < 2 || self.threads < 2 {
            return work();
        }
        let start = || Pool::start(self.threads - 1, |main| thread::Builder::new().spawn(main));
        let pool = self.pool.get_or_init(start).as_ref();
        let Some((running, count)) = pool.and_then(Pool::running) else {
            return work();
        };
        running.in_place_scope(|scope| {
            for _ in 0..count.min(threads - 1) {
                scope.spawn(|_| work());
            }
            work();
        });
    }
}

impl Pool {
    /// Starts up to `count` threads with `spawn`, which gets what a thread runs. If it fails, the pool has the threads
    /// before that.
    fn start(
        count: usize,
        mut spawn: impl FnMut(Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>>,
    ) -> Option<Self> {
        // `ThreadPoolBuilder` gives up if one thread does not start. So they all start before it, and wait for it.
        let mut threads = Vec::with_capacity(count);
        let mut waiting = Vec::with_capacity(count);
        for _ in 0..count {
            let (sender, receiver) = mpsc::channel::<ThreadBuilder>();
            let main = move || {
                if let Ok(thread) = receiver.recv() {
                    thread.run();
                }
            };
            match spawn(Box::new(main)) {
                Ok(thread) => threads.push(thread),
                Err(_) => break,
            }
            waiting.push(sender);
        }
        if threads.is_empty() {
            return None;
        }
        let pool = ThreadPoolBuilder::new()
            .num_threads(threads.len())
            .spawn_handler(|thread| {
                let sent = waiting[thread.index()].send(thread);
                sent.map_err(|_| io::ErrorKind::BrokenPipe.into())
            })
            .build();
        Some(Self {
            process: process::id(),
            pool: pool.ok(),
            threads,
        })
    }

    /// The pool and how many threads it has, if they are in this process.
    fn running(&self) -> Option<(&ThreadPool, usize)> {
        let pool = self.pool.as_ref().filter(|_| self.process == process::id())?;
        Some((pool, self.threads.len()))
    }
}

impl Drop for Pool {
    /// Waits for the threads to end. `ThreadPool` does not do it, but the library may be unloaded after this.
    fn drop(&mut self) {
        let pool = self.pool.take();
        if self.process != process::id() {
            // The threads are not in this process, so nothing would answer.
            mem::forget((pool, mem::take(&mut self.threads)));
            return;
        }
        drop(pool);
        for thread in self.threads.drain(..) {
            // Its panic, if any, went to the caller of `run` already.
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Barrier;

    use super::*;

    #[test]
    fn the_caller_works_alone_without_threads() {
        for (count, threads) in [(0, 1), (1, 1), (1, 4), (4, 1)] {
            let calls = AtomicUsize::new(0);
            Workers::new(count).run(threads, &|| {
                calls.fetch_add(1, Ordering::Relaxed);
            });
            assert_eq!(calls.into_inner(), 1, "{count} threads, {threads} wanted");
        }
    }

    #[test]
    fn the_same_threads_do_all_the_work() {
        let workers = Workers::new(4);
        for round in 0..100 {
            let next = AtomicUsize::new(0);
            workers.run(2 + round % 4, &|| while next.fetch_add(1, Ordering::Relaxed) < 50 {});
            assert!(next.into_inner() > 50);
        }
        let pool = workers.pool.get().and_then(Option::as_ref);
        assert_eq!(pool.expect("the threads started").threads.len(), 3);
    }

    /// The work goes to the threads that start.
    #[test]
    fn some_threads_may_not_start() {
        for available in 0..3 {
            let mut left = available;
            let pool = Pool::start(3, |main| {
                if left == 0 {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                left -= 1;
                thread::Builder::new().spawn(main)
            });
            assert_eq!(pool.as_ref().map_or(0, |pool| pool.threads.len()), available);
            let workers = Workers::new(4);
            assert!(workers.pool.set(pool).is_ok());
            // It only ends if all the threads work at the same time.
            let together = Barrier::new(available + 1);
            workers.run(4, &|| {
                together.wait();
            });
        }
    }
}
