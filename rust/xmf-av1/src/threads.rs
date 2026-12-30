//! Runs work on several threads.

use std::sync::{mpsc, Mutex, PoisonError};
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

/// Values that wait for the second step of a [`pipeline`]. When there are more, the first step waits.
const MAX_WAITING: usize = 4;

/// Runs two steps at the same time. `first` gives values to the function that it gets, and `second` uses them in the same
/// order, on another thread.
///
/// That function returns another value whose memory can be used again. `spare` keeps them between two calls.
pub fn pipeline<T: Send + Default, R>(
    spare: &mut Vec<T>,
    mut second: impl FnMut(&mut T) + Send,
    first: impl FnOnce(&mut dyn FnMut(T) -> T) -> R,
) -> R {
    let (sender, receiver) = mpsc::channel::<T>();
    let (back, used) = mpsc::channel::<T>();
    spare.resize_with(MAX_WAITING, T::default);
    for value in spare.drain(..) {
        // The other end is just below.
        let _ = back.send(value);
    }
    let result = thread::scope(|scope| {
        scope.spawn(move || {
            for mut value in receiver {
                second(&mut value);
                if back.send(value).is_err() {
                    return;
                }
            }
        });
        // The thread only stops before the end when it panics, and then the scope panics too. The sender must end here, so
        // that the thread does.
        let used = &used;
        let mut give = move |value| {
            let _ = sender.send(value);
            used.recv().unwrap_or_default()
        };
        first(&mut give)
    });
    spare.extend(used.try_iter());
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_and_steps_keep_their_order() {
        let squares = run_jobs(3, (0..20).collect(), |value: u32| value * value);
        assert!(squares.iter().zip(0..).all(|(square, value)| *square == value * value));

        let mut spare = Vec::new();
        for _ in 0..2 {
            let mut seen = Vec::new();
            let first = |next: &mut dyn FnMut(Vec<u32>) -> Vec<u32>| {
                let mut value = Vec::new();
                for index in 0..50 {
                    value.clear();
                    value.push(index);
                    value = next(value);
                }
                50
            };
            let count = pipeline(&mut spare, |value: &mut Vec<u32>| seen.push(value[0]), first);
            assert_eq!(count, 50);
            assert_eq!(seen, (0..50).collect::<Vec<_>>());
            assert_eq!(spare.len(), MAX_WAITING);
        }
    }
}
