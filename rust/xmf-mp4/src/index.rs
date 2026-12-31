//! Position, size and duration of each sample.

/// Limit on the number of samples of a file, so that its index stays below 4 GiB. This is 12 days at 60 frames per second.
pub(crate) const MAX_SAMPLES: usize = 1 << 26;

/// Longest duration of a sample. Some players take durations as signed.
pub(crate) const MAX_SAMPLE_DURATION: u64 = i32::MAX as u64;

/// The samples of a track, in the order of their timestamps.
///
/// Runs and chunks make it about as small as in the file: 4 bytes per sample, 8 more when the duration changes, 4 more
/// for key frames, and 16 bytes per chunk.
#[derive(Debug, Clone, Default)]
pub(crate) struct SampleIndex {
    sizes: Vec<u32>,
    runs: Vec<Run>,
    /// Numbers of the key frames, starting at 1.
    keyframes: Vec<u32>,
    chunks: Vec<Chunk>,
    duration: u64,
    data_len: u64,
}

/// Consecutive samples that have the same duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) count: u32,
    pub(crate) duration: u32,
}

/// Consecutive samples whose data is contiguous.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Chunk {
    pub(crate) offset: u64,
    /// Total size of its samples.
    pub(crate) len: u64,
    pub(crate) sample_count: u32,
    /// Position of the description of its samples, starting at 0.
    pub(crate) description: u32,
}

/// Sample found in the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sample {
    pub(crate) offset: u64,
    pub(crate) len: u32,
    pub(crate) time: u64,
    pub(crate) is_keyframe: bool,
    pub(crate) description: u32,
}

impl SampleIndex {
    /// Starts a chunk, which contains the samples pushed next.
    pub(crate) fn push_chunk(&mut self, offset: u64, description: u32) {
        // Tables do not have empty chunks.
        if self.chunks.last().is_some_and(|chunk| chunk.sample_count == 0) {
            self.chunks.pop();
        }
        self.chunks.push(Chunk {
            offset,
            len: 0,
            sample_count: 0,
            description,
        });
    }

    /// Adds a sample to the last chunk. Returns `false` when there are too many samples, or no chunk.
    #[must_use]
    pub(crate) fn push_sample(&mut self, len: u32, duration: u32, is_keyframe: bool) -> bool {
        let Some(chunk) = self.chunks.last_mut().filter(|_| self.sizes.len() < MAX_SAMPLES) else {
            return false;
        };
        chunk.len += u64::from(len);
        self.data_len += u64::from(len);
        chunk.sample_count += 1;
        self.sizes.push(len);
        if is_keyframe {
            self.keyframes.push(self.len());
        }
        self.push_duration(duration);
        true
    }

    fn push_duration(&mut self, duration: u32) {
        self.duration += u64::from(duration);
        match self.runs.last_mut() {
            Some(run) if run.duration == duration => run.count += 1,
            _ => self.runs.push(Run { count: 1, duration }),
        }
    }

    /// Makes the last sample longer, within the limits of its duration.
    pub(crate) fn extend_last_sample(&mut self, by: u64) {
        let Some(run) = self.runs.last_mut().filter(|_| by > 0) else {
            return;
        };
        let duration = run.duration;
        run.count -= 1;
        if run.count == 0 {
            self.runs.pop();
        }
        self.duration -= u64::from(duration);
        let extended = u64::from(duration).saturating_add(by).min(MAX_SAMPLE_DURATION);
        self.push_duration(u32::try_from(extended).unwrap_or(duration));
    }

    /// Number of samples.
    pub(crate) fn len(&self) -> u32 {
        u32::try_from(self.sizes.len()).unwrap_or(u32::MAX)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.sizes.is_empty()
    }

    pub(crate) fn sizes(&self) -> &[u32] {
        &self.sizes
    }

    pub(crate) fn runs(&self) -> &[Run] {
        &self.runs
    }

    pub(crate) fn keyframes(&self) -> &[u32] {
        &self.keyframes
    }

    /// The chunks that have samples.
    pub(crate) fn chunks(&self) -> &[Chunk] {
        match self.chunks.split_last() {
            Some((last, others)) if last.sample_count == 0 => others,
            _ => &self.chunks,
        }
    }

    /// Returns the position of the last key frame that starts at `time` or before, or of the first one if they all come
    /// later. Positions start at 0. Returns `None` when there is no key frame.
    pub(crate) fn find_keyframe(&self, time: u64) -> Option<u32> {
        // Number of samples that start at this time or before.
        let mut started = 0;
        let mut rest = time;
        for run in &self.runs {
            let count = match rest.checked_div(run.duration.into()) {
                Some(steps) => u32::try_from(steps).map_or(run.count, |steps| run.count.min(steps.saturating_add(1))),
                None => run.count,
            };
            started += count;
            let duration = u64::from(run.count) * u64::from(run.duration);
            // The next run starts when this one ends.
            if count < run.count || duration > rest {
                break;
            }
            rest -= duration;
        }
        let after = self.keyframes.partition_point(|number| *number <= started);
        self.keyframes.get(after.saturating_sub(1)).map(|number| number - 1)
    }

    /// Total duration.
    pub(crate) fn duration(&self) -> u64 {
        self.duration
    }

    /// Total size of the samples.
    pub(crate) fn data_len(&self) -> u64 {
        self.data_len
    }

    /// Tells where a chunk is.
    pub(crate) fn move_chunk(&mut self, position: usize, offset: u64) {
        if let Some(chunk) = self.chunks.get_mut(position) {
            chunk.offset = offset;
        }
    }

    /// Returns the position of the first sample that ends after `time`, or the number of samples if there is none.
    pub(crate) fn find_end_after(&self, time: u64) -> u32 {
        let mut position = 0;
        let mut rest = time;
        for run in &self.runs {
            let count = match rest.checked_div(run.duration.into()) {
                Some(steps) => u32::try_from(steps).map_or(run.count, |steps| run.count.min(steps)),
                None => run.count,
            };
            position += count;
            if count < run.count {
                break;
            }
            rest -= u64::from(run.count) * u64::from(run.duration);
        }
        position
    }
}

/// Position in a [`SampleIndex`].
#[derive(Debug, Clone, Default)]
pub(crate) struct SampleCursor {
    sample: usize,
    chunk: usize,
    samples_in_chunk: u32,
    bytes_in_chunk: u64,
    run: usize,
    samples_in_run: u32,
    keyframe: usize,
    time: u64,
}

impl SampleCursor {
    /// Returns the cursor before the sample at `position`, which starts at 0.
    pub(crate) fn at(index: &SampleIndex, position: u32) -> Self {
        let mut cursor = Self {
            keyframe: index.keyframes.partition_point(|number| *number <= position),
            ..Self::default()
        };
        let mut rest = position;
        for run in &index.runs {
            cursor.samples_in_run = rest.min(run.count);
            cursor.time += u64::from(cursor.samples_in_run) * u64::from(run.duration);
            if rest <= run.count {
                break;
            }
            rest -= run.count;
            cursor.run += 1;
        }
        let mut rest = position;
        for chunk in &index.chunks {
            cursor.samples_in_chunk = rest.min(chunk.sample_count);
            if rest <= chunk.sample_count {
                break;
            }
            rest -= chunk.sample_count;
            cursor.chunk += 1;
        }
        cursor.sample = usize::try_from(position).unwrap_or(usize::MAX);
        let first = cursor
            .sample
            .saturating_sub(usize::try_from(cursor.samples_in_chunk).unwrap_or(usize::MAX));
        let sizes = index.sizes.get(first..cursor.sample).unwrap_or_default();
        cursor.bytes_in_chunk = sizes.iter().map(|size| u64::from(*size)).sum();
        cursor
    }

    /// Returns whether there is no next sample.
    pub(crate) fn is_at_end(&self, index: &SampleIndex) -> bool {
        self.sample >= index.sizes.len()
    }

    /// Returns the next sample of `index`, which must always be the same one.
    pub(crate) fn next(&mut self, index: &SampleIndex) -> Option<Sample> {
        let len = *index.sizes.get(self.sample)?;
        self.sample += 1;

        let mut chunk = index.chunks.get(self.chunk)?;
        if self.samples_in_chunk == chunk.sample_count {
            self.chunk += 1;
            (self.samples_in_chunk, self.bytes_in_chunk) = (0, 0);
            chunk = index.chunks.get(self.chunk)?;
        }
        let offset = chunk.offset + self.bytes_in_chunk;
        self.samples_in_chunk += 1;
        self.bytes_in_chunk += u64::from(len);

        let mut run = index.runs.get(self.run)?;
        if self.samples_in_run == run.count {
            self.run += 1;
            self.samples_in_run = 0;
            run = index.runs.get(self.run)?;
        }
        self.samples_in_run += 1;
        let time = self.time;
        self.time += u64::from(run.duration);

        let is_keyframe = index
            .keyframes
            .get(self.keyframe)
            .is_some_and(|number| usize::try_from(*number).ok() == Some(self.sample));
        if is_keyframe {
            self.keyframe += 1;
        }
        Some(Sample {
            offset,
            len,
            time,
            is_keyframe,
            description: chunk.description,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lengths, durations and types of the samples, in chunks of different lengths.
    fn index() -> (SampleIndex, Vec<Sample>) {
        let mut index = SampleIndex::default();
        let mut samples = Vec::new();
        let mut time = 0;
        let mut number = 0;
        for (chunk, count) in (0u32..).zip([1, 3, 1, 5, 2, 4]) {
            let mut offset = u64::from(chunk) * 1000;
            index.push_chunk(offset, chunk % 2);
            for _ in 0..count {
                let duration = [10, 10, 10, 0, 0, 7, 7, 25][number % 8];
                let is_keyframe = [2, 3, 4, 9, 15].contains(&number);
                let len = 5 + u32::try_from(number).expect("small number");
                assert!(index.push_sample(len, duration, is_keyframe));
                samples.push(Sample {
                    offset,
                    len,
                    time,
                    is_keyframe,
                    description: chunk % 2,
                });
                offset += u64::from(len);
                time += u64::from(duration);
                number += 1;
            }
        }
        (index, samples)
    }

    #[test]
    fn cursors_can_start_anywhere() {
        let (index, samples) = index();
        for position in 0..=index.len() {
            let mut cursor = SampleCursor::at(&index, position);
            let rest: Vec<_> = std::iter::from_fn(|| cursor.next(&index)).collect();
            assert_eq!(rest, samples[position as usize..], "{position}");
        }
    }

    #[test]
    fn key_frames_are_found_by_time() {
        let (index, samples) = index();
        for time in (0..=index.duration() + 30).chain([u64::MAX]) {
            let is_keyframe = |sample: &Sample| sample.is_keyframe;
            let first = samples.iter().position(is_keyframe);
            let expected = samples
                .iter()
                .rposition(|sample| is_keyframe(sample) && sample.time <= time);
            let found = index.find_keyframe(time).map(|position| position as usize);
            assert_eq!(found, expected.or(first), "{time}");
        }
        assert_eq!(SampleIndex::default().find_keyframe(5), None);
        for time in (0..=index.duration() + 30).chain([u64::MAX]) {
            let ends_after = |(position, sample): (usize, &Sample)| {
                let end = samples.get(position + 1).map_or(index.duration(), |next| next.time);
                (end > time && end > sample.time).then_some(position)
            };
            let expected = samples.iter().enumerate().find_map(ends_after);
            let found = index.find_end_after(time) as usize;
            assert_eq!(found, expected.unwrap_or(samples.len()), "{time}");
        }
        let mut without = SampleIndex::default();
        without.push_chunk(0, 0);
        assert!(without.push_sample(1, 1, false));
        assert_eq!(without.find_keyframe(0), None);
    }
}
