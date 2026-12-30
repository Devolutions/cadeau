//! Runs independent work on several threads.

use std::sync::{Mutex, PoisonError};
use std::thread;

/// Calls `run` for each job, on at most `threads` threads with the calling one. The results are in the order of the jobs.
pub fn run_jobs<T: Send, R: Send>(threads: usize, jobs: Vec<T>, run: impl Fn(T) -> R + Sync) -> Vec<R> {
    let threads = threads.min(jobs.len());
    if threads <= 1 {
        return jobs.into_iter().map(run).collect();
    }
    let count = jobs.len();
    let jobs = Mutex::new(jobs.into_iter().enumerate());
    let results = Mutex::new((0..count).map(|_| None).collect::<Vec<Option<R>>>());
    let work = || loop {
        let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).next();
        let Some((index, job)) = job else { return };
        let result = run(job);
        results.lock().unwrap_or_else(PoisonError::into_inner)[index] = Some(result);
    };
    thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(work);
        }
        work();
    });
    let results = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    results.into_iter().flatten().collect()
}
