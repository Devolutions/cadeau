//! Choice of the filter level, and filter of the frame, on several threads.
//!
//! The threads process rows of macroblocks, each a little behind the row above: first with the levels to compare, as many
//! times as needed, then with the chosen level. The result is the same as with one thread.

use core::iter::{empty, repeat_with};
use core::ops::Range;
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, PoisonError, RwLock, RwLockReadGuard};

use crate::common::frame::{FrameBuffer, Part, RowSamples};
use crate::common::loop_filter::{FilterKind, LoopFilter};
use crate::common::memory::{collected, filled};
use crate::common::modes::ModeGrid;
use crate::common::wavefront::{lock, Round, RowWork, Wavefront};
use crate::common::workers::Workers;
use crate::encoder::filter_level::{
    compared_lines, find_unfiltered, Changes, Errors, FilterSettings, LevelBuffers, LevelChoice, LevelMask, LevelRow,
    UnfilteredMb, MAX_LEVELS, OVERLAP,
};

/// Macroblocks to filter with several levels before the row below can use them. See [`Round::step`].
///
/// Most of them can take very little time.
const COMPARE_STEP: usize = 24;

/// The same with a single level.
const FILTER_STEP: usize = 12;

/// Something that one of the threads does while the others filter.
pub(crate) struct Job<'a> {
    is_waiting: AtomicBool,
    work: Mutex<Option<Box<dyn FnOnce() + Send + 'a>>>,
}

impl<'a> Job<'a> {
    pub(crate) fn new(work: impl FnOnce() + Send + 'a) -> Self {
        Self {
            is_waiting: AtomicBool::new(true),
            work: Mutex::new(Some(Box::new(work))),
        }
    }

    /// Does the work if no thread has it. Returns `false` otherwise.
    fn run(&self) -> bool {
        if !self.is_waiting.load(SeqCst) || !self.is_waiting.swap(false, SeqCst) {
            return false;
        }
        let work = lock(&self.work).take();
        work.map(|work| work()).is_some()
    }
}

/// Runs the first one of `jobs` that no thread has. Returns `false` if there is none.
pub(crate) fn run_a_job(jobs: &[Job<'_>]) -> bool {
    jobs.iter().any(Job::run)
}

/// Memory for a row that is filtered with several levels.
struct CompareBuffers {
    levels: LevelBuffers,
    errors: Errors,
}

/// The end of a row that was filtered with several levels, for the row below.
struct RowBottom {
    /// The last [`OVERLAP`] lines, one after the other, for each level.
    samples: [Vec<u8>; MAX_LEVELS],
    /// See [`Changes::bottom`].
    changes: Vec<LevelMask>,
}

impl RowBottom {
    fn new(mb_cols: usize) -> Option<Self> {
        let lines = || filled(0, OVERLAP * 16 * mb_cols);
        Some(Self {
            samples: [lines()?, lines()?, lines()?],
            changes: filled(0, mb_cols)?,
        })
    }
}

/// Memory for the threads that filter a frame.
pub(crate) struct FilterThreads {
    rows: Vec<CompareBuffers>,
    /// One more than `rows`: a row can start while the first one of the others still needs the row above it.
    bottoms: Vec<Mutex<RowBottom>>,
    /// For all macroblocks of the frame.
    unfiltered: Vec<UnfilteredMb>,
    /// Has room for all levels.
    filters: Vec<LoopFilter>,
    /// Rows for the chosen level, each with the one above.
    windows: Vec<FrameBuffer>,
}

impl FilterThreads {
    /// `rows` is the number of rows to process at the same time. Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize, mb_rows: usize, rows: usize) -> Option<Self> {
        let buffers = || {
            Some(CompareBuffers {
                levels: LevelBuffers::new(mb_cols)?,
                errors: [0; MAX_LEVELS],
            })
        };
        Some(Self {
            rows: collected(rows, repeat_with(buffers))?,
            bottoms: collected(rows + 1, repeat_with(|| RowBottom::new(mb_cols).map(Mutex::new)))?,
            unfiltered: filled(UnfilteredMb::UNKNOWN, mb_cols * mb_rows)?,
            filters: collected(MAX_LEVELS, empty())?,
            windows: collected(rows, repeat_with(|| FrameBuffer::new_window(mb_cols)))?,
        })
    }

    /// Chooses a level. The frame must have several rows of macroblocks. The threads also run `jobs`.
    pub(crate) fn choose(
        &mut self,
        settings: FilterSettings<'_>,
        choice: LevelChoice,
        frame: &FrameBuffer,
        workers: &Workers,
        jobs: &[Job<'_>],
    ) -> u8 {
        let mb_cols = settings.modes.row(0).len();
        let mut comparison = Comparison {
            choice,
            filters: core::mem::take(&mut self.filters),
            is_first: true,
        };
        comparison.prepare_filters(&settings);
        let work = ComparedFrame {
            settings,
            frame,
            unfiltered: self.unfiltered.chunks_exact_mut(mb_cols).map(Mutex::new).collect(),
            bottoms: &self.bottoms,
            comparison: RwLock::new(comparison),
            errors: Mutex::new([0; MAX_LEVELS]),
            jobs,
        };
        let round = work.round(&work.comparison().choice);
        let wavefront = Wavefront::new(&work, round, &mut self.rows);
        workers.run(workers.threads(), &|| wavefront.run());
        // If the comparison is over before a thread takes them.
        while run_a_job(jobs) {}
        let comparison = work.comparison.into_inner().unwrap_or_else(PoisonError::into_inner);
        self.filters = comparison.filters;
        comparison.choice.best()
    }

    /// Filters a frame. The threads also run `jobs`.
    pub(crate) fn filter(
        &mut self,
        filter: &LoopFilter,
        modes: &ModeGrid,
        frame: &mut FrameBuffer,
        workers: &Workers,
        jobs: &[Job<'_>],
    ) {
        let work = FilteredFrame {
            filter,
            modes,
            mb_cols: modes.row(0).len(),
            rows: frame.rows_mut().map(Mutex::new).collect(),
            jobs,
        };
        let round = Round {
            rows: work.rows.len(),
            cols: work.mb_cols,
            step: FILTER_STEP,
            delay: 1,
        };
        let wavefront = Wavefront::new(&work, round, &mut self.windows);
        workers.run(workers.threads(), &|| wavefront.run());
        while run_a_job(jobs) {}
    }
}

/// A frame that several threads filter to compare levels.
struct ComparedFrame<'a, 'b> {
    settings: FilterSettings<'a>,
    frame: &'a FrameBuffer,
    /// By row. Only the thread that filters a row uses it.
    unfiltered: Vec<Mutex<&'a mut [UnfilteredMb]>>,
    /// By row of the round, modulo the length.
    bottoms: &'a [Mutex<RowBottom>],
    comparison: RwLock<Comparison>,
    errors: Mutex<Errors>,
    jobs: &'a [Job<'b>],
}

/// The levels that a round compares.
struct Comparison {
    choice: LevelChoice,
    /// By level.
    filters: Vec<LoopFilter>,
    is_first: bool,
}

impl Comparison {
    /// Prepares the filters of the levels of `choice`.
    fn prepare_filters(&mut self, settings: &FilterSettings<'_>) {
        self.filters.clear();
        let levels = self.choice.levels().iter();
        self.filters.extend(levels.map(|&level| settings.filter(level)));
    }
}

impl ComparedFrame<'_, '_> {
    fn comparison(&self) -> RwLockReadGuard<'_, Comparison> {
        self.comparison.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn round(&self, choice: &LevelChoice) -> Round {
        Round {
            rows: choice.area().mb_rows,
            cols: self.settings.modes.row(0).len(),
            step: COMPARE_STEP,
            delay: 1,
        }
    }

    fn bottom(&self, row: usize) -> &Mutex<RowBottom> {
        &self.bottoms[row % self.bottoms.len()]
    }

    fn level_row<'b>(&'b self, row: usize, comparison: &'b Comparison) -> LevelRow<'b> {
        let area = comparison.choice.area();
        let mb_row = area.first_mb_row + row;
        LevelRow {
            luma: &self.frame.planes[0],
            image: self.settings.image,
            filters: &comparison.filters,
            mb_row,
            infos: self.settings.modes.row(mb_row),
            has_top_edge: area.is_partial || mb_row > 0,
            lines: compared_lines(&area, mb_row),
        }
    }
}

impl RowWork for ComparedFrame<'_, '_> {
    type Buffers = CompareBuffers;

    fn start(&self, row: usize, buffers: &mut CompareBuffers) {
        buffers.errors = [0; MAX_LEVELS];
        buffers.levels.left_changes = 0;
        let comparison = &*self.comparison();
        if comparison.is_first {
            let row = self.level_row(row, comparison);
            let mut unfiltered = lock(&self.unfiltered[row.mb_row]);
            unfiltered.fill(UnfilteredMb::UNKNOWN);
            if self.settings.kind == FilterKind::Normal {
                let position = row.luma.at(0, row.mb_row * 16);
                let filter = &comparison.filters[0];
                find_unfiltered(filter, row.luma, position, row.infos, row.has_top_edge, &mut unfiltered);
            }
        }
    }

    fn advance(&self, row: usize, cols: Range<usize>, _is_first: bool, buffers: &mut CompareBuffers) {
        let CompareBuffers { levels, errors } = buffers;
        let comparison = self.comparison();
        let level_row = self.level_row(row, &comparison);
        let width = level_row.infos.len() * 16;
        let level_count = comparison.filters.len();
        if row > 0 {
            let bottom = lock(self.bottom(row - 1));
            for (changes, &bottom) in levels.changes[cols.clone()]
                .iter_mut()
                .zip(&bottom.changes[cols.clone()])
            {
                changes.bottom = bottom;
            }
            let xs = cols.start * 16..cols.end * 16;
            for (filtered, samples) in levels.filtered[..level_count].iter_mut().zip(&bottom.samples) {
                for (line, samples) in samples.chunks_exact(width).enumerate() {
                    let to = filtered.at(xs.start, 16 - OVERLAP + line);
                    filtered.data[to..to + xs.len()].copy_from_slice(&samples[xs.clone()]);
                }
            }
        } else {
            levels.changes[cols.clone()].fill(Changes::default());
        }

        let mut unfiltered = lock(&self.unfiltered[level_row.mb_row]);
        level_row.filter(cols.clone(), &unfiltered, levels);

        // The filter of an edge also changes the macroblock on the left.
        let first = cols.start.saturating_sub(1);
        {
            let bottom = &mut *lock(self.bottom(row));
            for (bottom, changes) in bottom.changes[first..cols.end]
                .iter_mut()
                .zip(&levels.changes[first..cols.end])
            {
                *bottom = changes.bottom;
            }
            let xs = first * 16..cols.end * 16;
            for (filtered, samples) in levels.filtered[..level_count].iter().zip(&mut bottom.samples) {
                for (line, samples) in samples.chunks_exact_mut(width).enumerate() {
                    let from = filtered.at(xs.start, 32 - OVERLAP + line);
                    samples[xs.clone()].copy_from_slice(&filtered.data[from..from + xs.len()]);
                }
            }
        }
        let is_end = cols.end == level_row.infos.len();
        let end = if is_end { cols.end } else { cols.end - 1 };
        level_row.add_errors(first..end, &mut unfiltered, levels, errors);
    }

    fn finish(&self, _row: usize, buffers: &mut CompareBuffers) {
        for (total, error) in lock(&self.errors).iter_mut().zip(buffers.errors) {
            *total = total.wrapping_add(error);
        }
    }

    fn next_round(&self) -> Option<Round> {
        let comparison = &mut *self.comparison.write().unwrap_or_else(PoisonError::into_inner);
        comparison.choice.update(&core::mem::take(&mut *lock(&self.errors)));
        comparison.prepare_filters(&self.settings);
        comparison.is_first = false;
        (!comparison.filters.is_empty()).then(|| self.round(&comparison.choice))
    }

    fn other_work(&self) -> bool {
        run_a_job(self.jobs)
    }
}

/// A frame that several threads filter.
struct FilteredFrame<'a, 'b> {
    filter: &'a LoopFilter,
    modes: &'a ModeGrid,
    mb_cols: usize,
    /// A thread never waits for the lock of a row while it has another one.
    rows: Vec<Mutex<RowSamples<'a>>>,
    jobs: &'a [Job<'b>],
}

impl RowWork for FilteredFrame<'_, '_> {
    /// The row and the one above.
    type Buffers = FrameBuffer;

    fn start(&self, row: usize, window: &mut FrameBuffer) {
        window.move_window(row);
    }

    fn advance(&self, row: usize, cols: Range<usize>, _is_first: bool, window: &mut FrameBuffer) {
        window.copy_from_row(row, &Part::of_mbs(&cols), &lock(&self.rows[row]));
        self.filter
            .filter_shared_row(&self.rows, row, cols, self.modes.row(row), window);
    }

    fn finish(&self, _row: usize, _window: &mut FrameBuffer) {}

    fn other_work(&self) -> bool {
        run_a_job(self.jobs)
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn jobs_run_once() {
        let counts = [const { AtomicUsize::new(0) }; 3];
        let jobs: Vec<_> = counts
            .iter()
            .map(|count| {
                Job::new(|| {
                    count.fetch_add(1, SeqCst);
                })
            })
            .collect();
        Workers::new(4).run(4, &|| while run_a_job(&jobs) {});
        assert!(!run_a_job(&jobs));
        assert_eq!(counts.each_ref().map(|count| count.load(SeqCst)), [1; 3]);
    }
}
