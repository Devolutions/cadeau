//! Runs work on several threads.

use std::sync::{mpsc, Mutex, PoisonError};
use std::{panic, thread};

use crate::memory::{reserve, OutOfMemory};

/// What starts a thread. It can fail, for example without memory for the stack of the thread.
fn builder() -> thread::Builder {
    let builder = thread::Builder::new();
    #[cfg(test)]
    if tests::HAS_NO_THREADS.get() {
        return builder.stack_size(usize::MAX / 2); // With 32 bits, a quarter can be available.
    }
    builder
}

/// Calls `run` for each job, on at most `threads` threads with the calling one. The results are in the order of the jobs.
///
/// When a thread cannot start, the others do its work.
pub fn run_jobs<T: Send, R: Send>(
    threads: usize,
    jobs: Vec<T>,
    run: impl Fn(T) -> R + Sync,
) -> Result<Vec<R>, OutOfMemory> {
    let count = jobs.len();
    let mut out = Vec::new();
    reserve(&mut out, count)?;
    let threads = threads.min(count);
    if threads <= 1 {
        out.extend(jobs.into_iter().map(run));
        return Ok(out);
    }
    let jobs = Mutex::new(jobs.into_iter().enumerate());
    let mut results: Vec<Option<R>> = Vec::new();
    reserve(&mut results, count)?;
    results.resize_with(count, || None);
    let results = Mutex::new(results);
    let work = || loop {
        let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).next();
        let Some((index, job)) = job else { return };
        let result = run(job);
        results.lock().unwrap_or_else(PoisonError::into_inner)[index] = Some(result);
    };
    thread::scope(|scope| {
        for _ in 1..threads {
            if builder().spawn_scoped(scope, work).is_err() {
                break;
            }
        }
        work();
    });
    let results = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    out.extend(results.into_iter().flatten());
    Ok(out)
}

/// Values that wait for the second step of a [`pipeline`]. When there are more, the first step waits.
const MAX_WAITING: usize = 4;

/// Runs two steps at the same time. `first` gives values to the function that it gets, and `second` uses them in the same
/// order, on another thread.
///
/// That function returns another value whose memory can be used again. `spare` keeps them between two calls.
///
/// The only error is a lack of memory for the second step. The first step then gets it at its next value. When the thread
/// cannot start, the calling one does both steps.
pub fn pipeline<T: Send + Default, R>(
    spare: &mut Vec<T>,
    mut second: impl FnMut(&mut T) -> Result<(), OutOfMemory> + Send,
    first: impl FnOnce(&mut dyn FnMut(T) -> Result<T, OutOfMemory>) -> R,
) -> Result<R, OutOfMemory> {
    // There is place for all values, with the one of the first step, so sending never waits. Channels without a limit
    // would allocate memory at any time.
    let (sender, receiver) = mpsc::sync_channel::<T>(MAX_WAITING + 1);
    let (back, used) = mpsc::sync_channel::<T>(MAX_WAITING + 1);
    spare.resize_with(MAX_WAITING, T::default);
    for value in spare.drain(..) {
        // The other end is just below.
        let _ = back.send(value);
    }
    let mut first = Some(first);
    let on_thread = &mut second;
    let result = thread::scope(|scope| {
        let work = move || {
            for mut value in receiver {
                on_thread(&mut value)?;
                if back.send(value).is_err() {
                    break;
                }
            }
            Ok(())
        };
        let thread = builder().spawn_scoped(scope, work).ok()?;
        let first = first.take()?;
        let result = {
            let used = &used;
            // The thread only stops before the end without memory, or when it panics. The sender must end here, so that
            // the thread does.
            let mut give = move |value| {
                sender.send(value).map_err(|_| OutOfMemory)?;
                used.recv().map_err(|_| OutOfMemory)
            };
            first(&mut give)
        };
        match thread.join() {
            Ok(end) => Some(end.map(|()| result)),
            Err(panic) => panic::resume_unwind(panic),
        }
    });
    spare.extend(used.try_iter());
    if let Some(first) = first {
        let mut end = Ok(());
        let result = first(&mut |mut value| {
            end = second(&mut value);
            end.map(|()| value)
        });
        return end.map(|()| result);
    }
    result.unwrap_or(Err(OutOfMemory))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        /// Whether no thread can start, for the functions that this one calls.
        pub static HAS_NO_THREADS: Cell<bool> = const { Cell::new(false) };
    }

    /// Runs a check with threads, and then when none can start.
    fn with_and_without_threads(check: impl Fn()) {
        check();
        HAS_NO_THREADS.set(true);
        assert!(thread::scope(|scope| builder().spawn_scoped(scope, || ()).is_err()));
        check();
        HAS_NO_THREADS.set(false);
    }

    #[test]
    fn jobs_and_steps_keep_their_order() {
        with_and_without_threads(check_order);
    }

    fn check_order() {
        let squares = run_jobs(3, (0..20).collect(), |value: u32| value * value).unwrap();
        assert!(squares.iter().zip(0..).all(|(square, value)| *square == value * value));

        let mut spare = Vec::new();
        for _ in 0..2 {
            let mut seen = Vec::new();
            let first = |next: &mut dyn FnMut(Vec<u32>) -> Result<Vec<u32>, OutOfMemory>| {
                let mut value = Vec::new();
                for index in 0..50 {
                    value.clear();
                    value.push(index);
                    value = next(value).unwrap();
                }
                50
            };
            let second = |value: &mut Vec<u32>| {
                seen.push(value[0]);
                Ok(())
            };
            assert_eq!(pipeline(&mut spare, second, first), Ok(50));
            assert_eq!(seen, (0..50).collect::<Vec<_>>());
            assert_eq!(spare.len(), MAX_WAITING);
        }
    }

    #[test]
    fn the_first_step_stops_when_the_second_one_has_no_memory() {
        with_and_without_threads(check_missing_memory);
    }

    fn check_missing_memory() {
        // Also for the last value, when the first step cannot see it.
        for last in [3, 50] {
            let second = |value: &mut u32| if *value == last { Err(OutOfMemory) } else { Ok(()) };
            let first = |next: &mut dyn FnMut(u32) -> Result<u32, OutOfMemory>| {
                (0..=50).try_for_each(|index| next(index).map(drop))
            };
            assert_eq!(pipeline(&mut Vec::new(), second, first), Err(OutOfMemory));
        }
    }
}
