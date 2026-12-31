//! Rows of macroblocks that several threads process at the same time.
//!
//! A macroblock can depend on the ones before it in its row, and on the row above up to the macroblock on its right. So
//! each row stays a little behind the row above. A thread takes the first row that has enough macroblocks to process, and
//! goes on until it has to wait for the row above.

use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread;

/// What to do with rows of macroblocks.
///
/// The rows are processed in rounds. A round only starts when the one before is complete.
pub(crate) trait RowWork: Sync {
    /// Memory for a row while it is processed.
    type Buffers: Send;

    /// Whether what a row needs, apart from the row above, is ready.
    fn is_available(&self, _row: usize) -> bool {
        true
    }

    /// Starts a row. `buffers` has what another row left there, or another round.
    fn start(&self, row: usize, buffers: &mut Self::Buffers);

    /// Processes some macroblocks of a row. The row above is done up to the macroblock after `cols`, if there is one.
    ///
    /// `is_first` tells whether all rows above are finished.
    fn advance(&self, row: usize, cols: Range<usize>, is_first: bool, buffers: &mut Self::Buffers);

    /// Ends a row. This is called for one row after the other, from the first one.
    fn finish(&self, row: usize, buffers: &mut Self::Buffers);

    /// Chooses what to do once all rows are finished: another round, or nothing more.
    fn next_round(&self) -> Option<Round> {
        None
    }

    /// Does something else that is ready, if there is something. Returns `false` if there was nothing to do.
    fn other_work(&self) -> bool {
        false
    }
}

/// Size of a round, and how the threads share it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Round {
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    /// Number of macroblocks, or a little less, that a thread processes before the row below can use them.
    ///
    /// With more, fewer rows can be processed at the same time. With less, the threads wait for each other more often.
    pub(crate) step: usize,
    /// How many macroblocks of the row above must be done before a row starts.
    pub(crate) delay: usize,
}

/// How many times a thread looks for work before it sleeps. Waking up takes longer than most waits.
const ATTEMPTS: usize = 2000;

/// The rows of all rounds, numbered from the first one of the first round.
pub(crate) struct Wavefront<'a, W: RowWork> {
    work: &'a W,
    /// The rows in progress, by number, modulo the length.
    slots: Vec<Slot<'a, W::Buffers>>,
    /// The buffers that no row uses. The last ones are the most likely to be in the cache of the thread that takes them.
    free_buffers: Mutex<Vec<&'a mut W::Buffers>>,
    /// Number of rows that are finished.
    finished: AtomicUsize,
    /// First row of the current round.
    first: AtomicUsize,
    /// End of the current round.
    end: AtomicUsize,
    cols: AtomicUsize,
    step: AtomicUsize,
    delay: AtomicUsize,
    /// Set after the last round, or if a thread panics.
    is_over: AtomicBool,
    sleepers: AtomicUsize,
    /// Number of times that sleeping threads were told that there is more work.
    calls: Mutex<usize>,
    wake: Condvar,
}

/// The alignment keeps the rows of different threads in different cache lines.
#[repr(align(128))]
struct Slot<'a, B> {
    /// See [`Progress`].
    progress: AtomicUsize,
    /// `None` if the row is not started.
    buffers: Mutex<Option<&'a mut B>>,
}

/// Number of a row plus one, and number of its macroblocks that are done, in a single value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Progress(usize);

impl Progress {
    /// Enough for the largest pictures, which have 1024 macroblocks per row.
    const COL_BITS: u32 = 11;

    fn new(row: usize, cols: usize) -> Self {
        Self((row + 1) << Self::COL_BITS | cols)
    }

    /// The macroblocks of `row` that are done, or `None` if this is about another row.
    fn of(self, row: usize) -> Option<usize> {
        (self.0 >> Self::COL_BITS == row + 1).then_some(self.0 & ((1 << Self::COL_BITS) - 1))
    }
}

/// Locks a mutex, even if a thread panicked with it. The panic goes to the caller of [`Workers::run`] anyway.
///
/// [`Workers::run`]: crate::common::workers::Workers::run
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a, W: RowWork> Wavefront<'a, W> {
    /// `buffers` limits the number of rows in progress. It should have at least one more than the number of threads.
    pub(crate) fn new(work: &'a W, round: Round, buffers: &'a mut [W::Buffers]) -> Self {
        let slots = buffers.iter().map(|_| Slot {
            progress: AtomicUsize::new(0),
            buffers: Mutex::new(None),
        });
        Self {
            work,
            slots: slots.collect(),
            free_buffers: Mutex::new(buffers.iter_mut().collect()),
            finished: AtomicUsize::new(0),
            first: AtomicUsize::new(0),
            end: AtomicUsize::new(round.rows),
            cols: AtomicUsize::new(round.cols),
            step: AtomicUsize::new(round.step),
            delay: AtomicUsize::new(round.delay),
            is_over: AtomicBool::new(round.rows == 0),
            sleepers: AtomicUsize::new(0),
            calls: Mutex::new(0),
            wake: Condvar::new(),
        }
    }

    /// Processes the rows, with the other threads that call this, until all rounds are complete.
    pub(crate) fn run(&self) {
        let _guard = PanicGuard(self);
        let mut attempts = 0;
        while !self.is_over.load(SeqCst) {
            if self.work.other_work() {
                attempts = 0;
                self.signal(false);
            } else if self.process_a_row() {
                attempts = 0;
            } else if attempts < ATTEMPTS {
                attempts += 1;
                core::hint::spin_loop();
            } else {
                attempts = 0;
                self.sleep();
            }
        }
    }

    /// Sleeps until there may be more work.
    fn sleep(&self) {
        self.sleepers.fetch_add(1, SeqCst);
        let calls = *lock(&self.calls);
        // What another thread did before it could see the new sleeper is visible here.
        if self.work.other_work() {
            self.signal(false);
        } else if !self.is_over.load(SeqCst) && !self.process_a_row() {
            let mut guard = lock(&self.calls);
            while *guard == calls && !self.is_over.load(SeqCst) {
                guard = self.wake.wait(guard).unwrap_or_else(PoisonError::into_inner);
            }
        }
        self.sleepers.fetch_sub(1, SeqCst);
    }

    /// Wakes up threads because there may be more work: one of them, or all.
    fn signal(&self, all: bool) {
        if self.sleepers.load(SeqCst) > 0 {
            *lock(&self.calls) += 1;
            if all {
                self.wake.notify_all();
            } else {
                self.wake.notify_one();
            }
        }
    }

    /// Processes the first row that is ready. Returns `false` if there is none.
    fn process_a_row(&self) -> bool {
        let finished = self.finished.load(SeqCst);
        let end = self.end.load(SeqCst).min(finished + self.slots.len());
        (finished..end).any(|row| self.process(row))
    }

    /// The macroblocks of a row that are done, or `None` if it is not started.
    fn done(&self, row: usize) -> Option<usize> {
        Progress(self.slots[row % self.slots.len()].progress.load(SeqCst)).of(row)
    }

    /// How many macroblocks of a row to process now, if `done` are done already.
    fn ready(&self, row: usize, done: Option<usize>) -> usize {
        let (cols, step) = (self.cols.load(SeqCst), self.step.load(SeqCst));
        let limit = match row.checked_sub(self.first.load(SeqCst)) {
            // Another thread just finished the round of this row.
            None => return 0,
            Some(row) if done.is_none() && !self.work.is_available(row) => return 0,
            Some(0) => cols,
            Some(_) => match self.done(row - 1) {
                Some(above) if above >= cols => cols,
                Some(above) if done.is_none() && above < self.delay.load(SeqCst) => 0,
                Some(above) => above.saturating_sub(1),
                None if self.finished.load(SeqCst) >= row => cols,
                None => 0,
            },
        };
        let done = done.unwrap_or(0);
        let count = limit.saturating_sub(done);
        // After a step of the row above, there is one macroblock less than a step to process. It must not wait for more.
        if count > step / 2 || limit == cols {
            count.min(step)
        } else {
            0
        }
    }

    /// Whether all macroblocks of a row are done, and it can be finished.
    fn is_complete(&self, row: usize, done: Option<usize>) -> bool {
        done == Some(self.cols.load(SeqCst)) && self.finished.load(SeqCst) == row
    }

    /// Processes the macroblocks of a row that are ready. Returns `false` if there are not enough of them.
    fn process(&self, row: usize) -> bool {
        // Without a lock, this does not slow down the thread that has the row.
        let done = self.done(row);
        if self.ready(row, done) == 0 && !self.is_complete(row, done) {
            return false;
        }
        let slot = &self.slots[row % self.slots.len()];
        let mut slot_buffers = match slot.buffers.try_lock() {
            Ok(buffers) => buffers,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        // As long as this row is not finished, the round stays the same.
        if self.finished.load(SeqCst) > row {
            return false;
        }
        // There are as many buffers as slots.
        let taken = slot_buffers.take().or_else(|| lock(&self.free_buffers).pop());
        let Some(buffers) = taken else {
            return false;
        };
        let first = self.first.load(SeqCst);
        let mut done = self.done(row);
        let mut has_steps = false;
        loop {
            let count = self.ready(row, done);
            if count == 0 {
                break;
            }
            if done.is_none() {
                self.work.start(row - first, buffers);
            }
            let start = done.unwrap_or(0);
            let is_first = self.finished.load(SeqCst) == row;
            self.work.advance(row - first, start..start + count, is_first, buffers);
            done = Some(start + count);
            slot.progress.store(Progress::new(row, start + count).0, SeqCst);
            self.signal(false);
            has_steps = true;
        }
        if !self.is_complete(row, done) {
            *slot_buffers = Some(buffers);
            return has_steps;
        }
        self.work.finish(row - first, buffers);
        lock(&self.free_buffers).push(buffers);
        let is_last = row + 1 == self.end.load(SeqCst);
        if is_last {
            self.start_next_round();
        }
        self.finished.store(row + 1, SeqCst);
        self.signal(is_last);
        true
    }

    /// Prepares the next round, which starts when the last row of this one counts as finished.
    fn start_next_round(&self) {
        match self.work.next_round() {
            Some(round) => {
                let first = self.end.load(SeqCst);
                self.first.store(first, SeqCst);
                self.cols.store(round.cols, SeqCst);
                self.step.store(round.step, SeqCst);
                self.delay.store(round.delay, SeqCst);
                self.end.store(first + round.rows, SeqCst);
            }
            None => self.is_over.store(true, SeqCst),
        }
    }
}

/// Stops the other threads if the current one panics.
struct PanicGuard<'a, 'b, W: RowWork>(&'a Wavefront<'b, W>);

impl<W: RowWork> Drop for PanicGuard<'_, '_, W> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.is_over.store(true, SeqCst);
            self.0.signal(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::AtomicU32;

    use super::*;
    use crate::common::workers::Workers;

    /// Checks the order of the macroblocks, in rounds of different sizes.
    struct Checks {
        rounds: Vec<Round>,
        round: AtomicUsize,
        /// How many macroblocks are done, by row of the current round.
        done: Vec<AtomicUsize>,
        finished: AtomicUsize,
        /// Rows that can start.
        available: AtomicUsize,
        total: AtomicU32,
    }

    impl RowWork for Checks {
        /// The row that uses the buffers.
        type Buffers = Option<usize>;

        fn is_available(&self, row: usize) -> bool {
            row < self.available.load(SeqCst)
        }

        fn start(&self, row: usize, buffers: &mut Option<usize>) {
            assert_eq!(buffers.replace(row), None);
            assert_eq!(self.done[row].load(SeqCst), 0);
            assert!(self.is_available(row));
        }

        fn advance(&self, row: usize, cols: Range<usize>, is_first: bool, buffers: &mut Option<usize>) {
            let round = self.rounds[self.round.load(SeqCst)];
            assert_eq!(*buffers, Some(row));
            assert!(!cols.is_empty() && cols.len() <= round.step || row == 0);
            if row > 0 {
                let above = self.done[row - 1].load(SeqCst);
                assert!(above > cols.end || above == round.cols, "{above} above {cols:?}");
            }
            if is_first {
                assert_eq!(self.finished.load(SeqCst), row);
            }
            assert_eq!(self.done[row].swap(cols.end, SeqCst), cols.start);
            self.total.fetch_add(cols.len() as u32, SeqCst);
        }

        fn finish(&self, row: usize, buffers: &mut Option<usize>) {
            assert_eq!(buffers.take(), Some(row));
            let round = self.rounds[self.round.load(SeqCst)];
            assert_eq!(self.done[row].load(SeqCst), round.cols);
            assert_eq!(self.finished.fetch_add(1, SeqCst), row);
        }

        fn next_round(&self) -> Option<Round> {
            let round = self.round.fetch_add(1, SeqCst);
            assert_eq!(self.finished.swap(0, SeqCst), self.rounds[round].rows);
            self.done.iter().for_each(|done| done.store(0, SeqCst));
            self.available.store(0, SeqCst);
            self.rounds.get(round + 1).copied()
        }

        fn other_work(&self) -> bool {
            let rows = self.rounds.iter().map(|round| round.rows).max().unwrap_or(0);
            let make_available = |available| (available < rows).then_some(available + 1);
            self.available.fetch_update(SeqCst, SeqCst, make_available).is_ok()
        }
    }

    #[test]
    fn rows_wait_for_the_ones_above() {
        let round = |rows, cols, step, delay| Round {
            rows,
            cols,
            step,
            delay,
        };
        for threads in 1..=5 {
            let workers = Workers::new(threads);
            for cols in [1, 2, 7, 8, 9, 40] {
                let rounds = vec![
                    round(1, cols, 8, 1),
                    round(9, cols, 1, 1),
                    round(12, cols, 4, cols / 2),
                    round(3, cols, 100, 1),
                    round(12, cols, 5, 1),
                ];
                let work = Checks {
                    round: AtomicUsize::new(0),
                    done: (0..12).map(|_| AtomicUsize::new(0)).collect(),
                    finished: AtomicUsize::new(0),
                    available: AtomicUsize::new(0),
                    total: AtomicU32::new(0),
                    rounds,
                };
                let mut buffers = vec![None; threads + 2];
                let wavefront = Wavefront::new(&work, work.rounds[0], &mut buffers);
                workers.run(threads, &|| wavefront.run());
                assert_eq!(work.round.into_inner(), 5);
                assert_eq!(work.total.into_inner(), 37 * cols as u32);
            }
        }
    }

    #[test]
    fn a_panic_ends_all_threads() {
        struct Panics;

        impl RowWork for Panics {
            type Buffers = ();

            fn start(&self, row: usize, _buffers: &mut ()) {
                assert!(row < 3, "expected");
            }

            fn advance(&self, _row: usize, _cols: Range<usize>, _is_first: bool, _buffers: &mut ()) {}

            fn finish(&self, _row: usize, _buffers: &mut ()) {}
        }

        let round = Round {
            rows: 10,
            cols: 10,
            step: 2,
            delay: 1,
        };
        let mut buffers = [(); 6];
        let wavefront = Wavefront::new(&Panics, round, &mut buffers);
        let run = || Workers::new(4).run(4, &|| wavefront.run());
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err());
    }
}
