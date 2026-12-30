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

    /// Total duration.
    pub(crate) fn duration(&self) -> u64 {
        self.duration
    }

    /// Total size of the samples.
    pub(crate) fn data_len(&self) -> u64 {
        self.data_len
    }

    /// Moves the chunks so that they follow each other from `offset`.
    pub(crate) fn relocate(&mut self, mut offset: u64) {
        for chunk in &mut self.chunks {
            chunk.offset = offset;
            offset += chunk.len;
        }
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
