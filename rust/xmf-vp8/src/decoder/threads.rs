//! Decoding of the macroblocks of a frame on several threads.
//!
//! The modes come one after the other in the packet, and so do the coefficients. One thread at a time reads the modes of a
//! row, and one thread at a time its coefficients, as soon as the modes are known. Meanwhile, the other threads predict and
//! filter the rows that are read, each a little behind the row above. The samples do not depend on the number of threads.

use core::iter::repeat_with;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, TryLockError};

use crate::common::context::EdgeContext;
use crate::common::frame::{FrameBuffer, Part, RowSamples};
use crate::common::loop_filter::LoopFilter;
use crate::common::memory::{collected, filled};
use crate::common::modes::{ModeGrid, ModeInfo, RefFrame};
use crate::common::predict::{self, MbPosition, MotionConfig};
use crate::common::wavefront::{lock, Round, RowWork, Wavefront};
use crate::common::workers::Workers;
use crate::decoder::header::{FrameHeader, TokenPartitions};
use crate::decoder::modes::ModeReader;
use crate::decoder::reconstruct;
use crate::decoder::tokens::{BlockProbs, Residual, RowReader};

/// Macroblocks to decode before the row below can use them. See [`Round::step`].
const STEP: usize = 8;

/// What a frame is decoded from.
pub(crate) struct FrameInput<'a, 'data> {
    pub(crate) header: &'a FrameHeader,
    pub(crate) motion_config: MotionConfig,
    /// By [`RefFrame`]. The first one is not used.
    pub(crate) references: [&'a FrameBuffer; 4],
    pub(crate) mode_reader: ModeReader<'a, 'data>,
    pub(crate) partitions: &'a mut TokenPartitions<'data>,
    /// By column.
    pub(crate) above_contexts: &'a mut [EdgeContext],
}

/// Memory for the threads of a decoder.
pub(crate) struct DecoderThreads {
    workers: Workers,
    /// Rows that are predicted and filtered, each with the one above.
    windows: Vec<FrameBuffer>,
    /// One more than `windows`: a row can start while the first one of the others still needs the row above it.
    last_lines: Vec<Mutex<LastLines>>,
    /// By row, modulo the length.
    residuals: Vec<Mutex<RowResiduals>>,
    /// The row whose modes are read, and the one above.
    modes: ModeGrid,
}

/// The last line of a row of macroblocks in each plane, before the filter.
struct LastLines([Vec<u8>; 3]);

/// The residuals of a row of macroblocks.
struct RowResiduals {
    /// Only for the macroblocks that have one. The others are empty.
    residuals: Vec<Residual>,
    /// Number of residuals that the macroblocks before each column have.
    counts: Vec<u16>,
    has_residual: Vec<bool>,
}

impl DecoderThreads {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize, threads: usize) -> Option<Self> {
        let rows = threads + 2;
        let last_lines = || {
            let line = |size| filled(0, mb_cols * size);
            Some(Mutex::new(LastLines([line(16)?, line(8)?, line(8)?])))
        };
        let residuals = || {
            Some(Mutex::new(RowResiduals {
                residuals: filled(Residual::default(), mb_cols)?,
                counts: filled(0, mb_cols)?,
                has_residual: filled(false, mb_cols)?,
            }))
        };
        Some(Self {
            workers: Workers::new(threads),
            windows: collected(rows, repeat_with(|| FrameBuffer::new_window(mb_cols)))?,
            last_lines: collected(rows + 1, repeat_with(last_lines))?,
            residuals: collected(rows, repeat_with(residuals))?,
            modes: ModeGrid::new_window(mb_cols)?,
        })
    }

    /// Decodes all macroblocks to `frame`, except its borders. `modes` has the ones of the last frame.
    pub(crate) fn decode(&mut self, input: FrameInput<'_, '_>, modes: &mut ModeGrid, frame: &mut FrameBuffer) {
        let mb_cols = modes.row(0).len();
        let work = ThreadedFrame {
            filter: input.header.loop_filter.as_ref(),
            motion_config: input.motion_config,
            references: input.references,
            mb_cols,
            infos: modes.rows_mut().map(Mutex::new).collect(),
            rows: frame.rows_mut().map(Mutex::new).collect(),
            last_lines: &self.last_lines,
            residuals: &self.residuals,
            read_modes: AtomicUsize::new(0),
            coefficients: Mutex::new(Coefficients {
                probs: input.mode_reader.coef_probs(),
                header: input.header,
                partitions: input.partitions,
                above_contexts: input.above_contexts,
            }),
            modes: Mutex::new(Modes {
                reader: input.mode_reader,
                window: &mut self.modes,
            }),
            read_coefficients: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
        };
        let round = Round {
            rows: work.rows.len(),
            cols: mb_cols,
            step: STEP,
            delay: 1,
        };
        let wavefront = Wavefront::new(&work, round, &mut self.windows);
        self.workers.run(self.workers.threads(), &|| wavefront.run());
    }
}

/// A frame that several threads decode.
struct ThreadedFrame<'a, 'data> {
    filter: Option<&'a LoopFilter>,
    motion_config: MotionConfig,
    references: [&'a FrameBuffer; 4],
    mb_cols: usize,
    /// By row.
    infos: Vec<Mutex<&'a mut [ModeInfo]>>,
    /// A thread never waits for the lock of a row while it has another one.
    rows: Vec<Mutex<RowSamples<'a>>>,
    last_lines: &'a [Mutex<LastLines>],
    residuals: &'a [Mutex<RowResiduals>],
    modes: Mutex<Modes<'a, 'data>>,
    /// Number of rows whose modes are known.
    read_modes: AtomicUsize,
    coefficients: Mutex<Coefficients<'a, 'data>>,
    /// Number of rows that can be predicted.
    read_coefficients: AtomicUsize,
    /// Number of rows that are complete.
    finished: AtomicUsize,
}

struct Modes<'a, 'data> {
    reader: ModeReader<'a, 'data>,
    window: &'a mut ModeGrid,
}

struct Coefficients<'a, 'data> {
    header: &'a FrameHeader,
    probs: &'a [BlockProbs; 4],
    partitions: &'a mut TokenPartitions<'data>,
    above_contexts: &'a mut [EdgeContext],
}

/// Locks a mutex if no thread has it, even if a thread panicked with it.
fn try_lock<T>(mutex: &Mutex<T>) -> Option<std::sync::MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(error)) => Some(error.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

impl ThreadedFrame<'_, '_> {
    /// The next row whose modes can be read.
    fn next_modes(&self) -> Option<usize> {
        let row = self.read_modes.load(SeqCst);
        (row < self.rows.len()).then_some(row)
    }

    /// The next row whose coefficients can be read.
    fn next_coefficients(&self) -> Option<usize> {
        let row = self.read_coefficients.load(SeqCst);
        let is_ready = row < self.read_modes.load(SeqCst) && row < self.finished.load(SeqCst) + self.residuals.len();
        is_ready.then_some(row)
    }

    fn read_modes(&self) -> bool {
        // This does not take the lock when there is nothing to do.
        if self.next_modes().is_none() {
            return false;
        }
        let Some(mut modes) = try_lock(&self.modes) else {
            return false;
        };
        let Some(row) = self.next_modes() else {
            return false;
        };
        let Modes { reader, window } = &mut *modes;
        window.move_to_next_row(row);
        let mut infos = lock(&self.infos[row]);
        window.row_mut(row).copy_from_slice(&infos);
        reader.read_row(window, row, self.rows.len(), self.mb_cols);
        infos.copy_from_slice(window.row(row));
        self.read_modes.store(row + 1, SeqCst);
        true
    }

    fn read_coefficients(&self) -> bool {
        if self.next_coefficients().is_none() {
            return false;
        }
        let Some(mut coefficients) = try_lock(&self.coefficients) else {
            return false;
        };
        let Some(row) = self.next_coefficients() else {
            return false;
        };
        let Coefficients {
            header,
            probs,
            partitions,
            above_contexts,
        } = &mut *coefficients;
        let RowResiduals {
            residuals,
            counts,
            has_residual,
        } = &mut *lock(&self.residuals[row % self.residuals.len()]);
        let mut reader = RowReader::new(partitions.of_row(row), probs, &header.dequantizers);
        let mut count = 0;
        for (col, info) in lock(&self.infos[row]).iter_mut().enumerate() {
            counts[col] = count as u16;
            has_residual[col] = reader.read(info, &mut above_contexts[col], &mut residuals[count]);
            count += usize::from(has_residual[col]);
        }
        self.read_coefficients.store(row + 1, SeqCst);
        true
    }

    /// Predicts some macroblocks, and adds their residuals.
    fn reconstruct(&self, row: usize, cols: Range<usize>, infos: &[ModeInfo], window: &mut FrameBuffer) {
        let RowResiduals {
            residuals,
            counts,
            has_residual,
        } = &mut *lock(&self.residuals[row % self.residuals.len()]);
        // Macroblocks to copy from a reference frame, together because this is faster.
        let mut copies = (RefFrame::Last, 0..0);
        let copy = |window: &mut FrameBuffer, (ref_frame, cols): &(RefFrame, Range<usize>)| {
            predict::copy_macroblocks(window, self.references[*ref_frame as usize], row, cols);
        };
        for col in cols {
            let info = &infos[col];
            if info.is_copy() && !has_residual[col] {
                if copies.0 != info.ref_frame || copies.1.end != col {
                    copy(window, &copies);
                    copies = (info.ref_frame, col..col);
                }
                copies.1.end = col + 1;
                continue;
            }
            let position = MbPosition { row, col };
            let residual = has_residual[col].then(|| &mut residuals[usize::from(counts[col])]);
            if info.ref_frame == RefFrame::Intra {
                // The prediction uses the macroblock on the left.
                copy(window, &copies);
                copies.1 = 0..0;
            } else if self.motion_config.has_full_pixel_chroma {
                // Then the prediction can leave some samples as they are.
                let end = col + 1;
                window.copy_from_row(row, &Part::of_mbs(&(col..end)), &lock(&self.rows[row]));
            }
            reconstruct::reconstruct(
                window,
                self.references[info.ref_frame as usize],
                position,
                info,
                self.motion_config,
                (self.rows.len(), self.mb_cols),
                residual,
            );
        }
        copy(window, &copies);
    }

    fn last_lines(&self, row: usize) -> &Mutex<LastLines> {
        &self.last_lines[row % self.last_lines.len()]
    }
}

impl LastLines {
    /// Copies the last line of some macroblocks of `row`.
    fn save(&mut self, row: usize, cols: &Range<usize>, window: &FrameBuffer) {
        for (p, (line, plane)) in self.0.iter_mut().zip(&window.planes).enumerate() {
            let size = predict::mb_size(p);
            let xs = cols.start * size..cols.end * size;
            let from = plane.at(xs.start, row * size + size - 1);
            line[xs.clone()].copy_from_slice(&plane.data[from..from + xs.len()]);
        }
    }

    /// The opposite of [`save`](Self::save).
    fn load(&self, row: usize, cols: &Range<usize>, window: &mut FrameBuffer) {
        for (p, (line, plane)) in self.0.iter().zip(&mut window.planes).enumerate() {
            let size = predict::mb_size(p);
            let xs = cols.start * size..cols.end * size;
            let to = plane.at(xs.start, row * size + size - 1);
            plane.data[to..to + xs.len()].copy_from_slice(&line[xs]);
        }
    }
}

impl RowWork for ThreadedFrame<'_, '_> {
    /// The row and the one above.
    type Buffers = FrameBuffer;

    fn is_available(&self, row: usize) -> bool {
        row < self.read_coefficients.load(SeqCst)
    }

    fn start(&self, row: usize, window: &mut FrameBuffer) {
        window.move_window(row);
        predict::fill_left_of_row(window, row);
        match row.checked_sub(1) {
            Some(above) => predict::fill_left_of_row(window, above),
            None => predict::fill_above_frame(window),
        }
    }

    fn advance(&self, row: usize, cols: Range<usize>, _is_first: bool, window: &mut FrameBuffer) {
        let is_end = cols.end == self.mb_cols;
        if let Some(above) = row.checked_sub(1) {
            // Up to the macroblock above, on the right.
            let first = if cols.start == 0 { 0 } else { cols.start + 1 };
            let end = if is_end { cols.end } else { cols.end + 1 };
            lock(self.last_lines(above)).load(above, &(first..end), window);
            if is_end {
                predict::extend_right_of_row(window, above);
            }
        }
        let infos = &**lock(&self.infos[row]);
        self.reconstruct(row, cols.clone(), infos, window);
        lock(self.last_lines(row)).save(row, &cols, window);

        match self.filter {
            // The filter is one macroblock late, because the next one uses samples that are not filtered.
            Some(filter) => {
                let end = if is_end { cols.end } else { cols.end - 1 };
                filter.filter_shared_row(&self.rows, row, cols.start.saturating_sub(1)..end, infos, window);
            }
            None => window.copy_to_row(row, &Part::of_mbs(&cols), &mut lock(&self.rows[row])),
        }
    }

    fn finish(&self, row: usize, _window: &mut FrameBuffer) {
        self.finished.store(row + 1, SeqCst);
    }

    fn other_work(&self) -> bool {
        self.read_coefficients() || self.read_modes()
    }
}
