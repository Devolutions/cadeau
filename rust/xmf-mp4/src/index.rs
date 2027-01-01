//! Position, size and duration of each sample.

use crate::movie::rescale;

/// Limit on the number of samples of a file, so that its index stays below 4 GiB. This is 12 days at 60 frames per second.
pub(crate) const MAX_SAMPLES: usize = 1 << 26;

/// Longest duration of a sample. Some players take durations as signed.
pub(crate) const MAX_SAMPLE_DURATION: u64 = i32::MAX as u64;

/// The samples of a track, in the order of their timestamps.
///
/// Runs and chunks make it about as small as in the file: 4 bytes per sample, 8 more when the duration or the composition offset
/// changes, 4 more for key frames if there are other frames, and 24 bytes per chunk.
#[derive(Debug, Clone, Default)]
pub(crate) struct SampleIndex {
    sizes: Vec<u32>,
    runs: Vec<Run>,
    /// How much later samples are shown than decoded. Empty as long as this is zero.
    offsets: Vec<OffsetRun>,
    /// Numbers of the key frames, starting at 1. Absent as long as all the samples are key frames.
    keyframes: Option<Vec<u32>>,
    /// What each sample tells about the others that it needs. Empty as long as nothing is known.
    dependencies: Vec<u8>,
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

/// Consecutive samples that have the same composition offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OffsetRun {
    pub(crate) count: u32,
    pub(crate) offset: i32,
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
    pub(crate) duration: u32,
    /// How much later it is shown than decoded.
    pub(crate) composition_offset: i32,
    pub(crate) is_keyframe: bool,
    /// As in an `sdtp` box, or zero if nothing is known.
    pub(crate) dependencies: u8,
    pub(crate) description: u32,
}

/// What is known of a sample besides its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct NewSample {
    pub(crate) len: u32,
    pub(crate) duration: u32,
    pub(crate) composition_offset: i32,
    pub(crate) is_keyframe: bool,
    /// As in an `sdtp` box.
    pub(crate) dependencies: u8,
}

/// A part of an index, to add it to another one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct IndexRange<'a> {
    index: &'a SampleIndex,
    /// Position of the first sample, starting at 0.
    pub(crate) start: u32,
    pub(crate) count: u32,
    /// What to add to the offsets of the data.
    pub(crate) base: u64,
    /// What to add to the composition offsets.
    pub(crate) composition_shift: i64,
    /// The new position of each description, or nothing if they do not change.
    pub(crate) descriptions: &'a [u32],
    /// Units of the times, and those of the other index if they are not the same.
    pub(crate) timescales: Option<(u32, u32)>,
}

impl<'a> IndexRange<'a> {
    /// Returns all the samples of an index.
    pub(crate) fn new(index: &'a SampleIndex) -> Self {
        Self {
            index,
            start: 0,
            count: index.len(),
            base: 0,
            composition_shift: 0,
            descriptions: &[],
            timescales: None,
        }
    }
}

impl From<&Sample> for NewSample {
    fn from(sample: &Sample) -> Self {
        Self {
            len: sample.len,
            duration: sample.duration,
            composition_offset: sample.composition_offset,
            is_keyframe: sample.is_keyframe,
            dependencies: sample.dependencies,
        }
    }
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
        self.push(NewSample {
            len,
            duration,
            is_keyframe,
            ..NewSample::default()
        })
    }

    /// Like [`push_sample`](Self::push_sample), with all that a sample can have.
    #[must_use]
    pub(crate) fn push(&mut self, sample: NewSample) -> bool {
        let NewSample { len, duration, .. } = sample;
        let count = self.sizes.len();
        let Some(chunk) = self.chunks.last_mut().filter(|_| count < MAX_SAMPLES) else {
            return false;
        };
        chunk.len += u64::from(len);
        self.data_len += u64::from(len);
        chunk.sample_count += 1;
        let previous = self.len();
        self.sizes.push(len);
        match &mut self.keyframes {
            Some(keyframes) if sample.is_keyframe => keyframes.push(previous + 1),
            None if !sample.is_keyframe => self.keyframes = Some((1..=previous).collect()),
            _ => {}
        }
        if sample.composition_offset != 0 || !self.offsets.is_empty() {
            self.push_offset(previous, sample.composition_offset);
        }
        if sample.dependencies != 0 && self.dependencies.is_empty() {
            self.dependencies.resize(count, 0);
        }
        if sample.dependencies != 0 || !self.dependencies.is_empty() {
            self.dependencies.push(sample.dependencies);
        }
        self.push_duration(duration);
        true
    }

    /// Adds samples of another index, up to the limit.
    pub(crate) fn push_range(&mut self, range: &IndexRange<'_>) {
        let mut cursor = SampleCursor::at(range.index, range.start);
        // Where the data of the last sample ends, and its description.
        let mut last = None;
        let to_own = |time| match range.timescales {
            Some((from, to)) => rescale(time, from, to),
            None => time,
        };
        for _ in 0..range.count {
            let Some(sample) = cursor.next(range.index) else {
                return;
            };
            let entry = usize::try_from(sample.description).unwrap_or(usize::MAX);
            let description = range.descriptions.get(entry).copied().unwrap_or(sample.description);
            let offset = sample.offset.saturating_add(range.base);
            if last != Some((offset, description)) {
                self.push_chunk(offset, description);
            }
            last = Some((offset + u64::from(sample.len), description));
            let mut new = NewSample::from(&sample);
            if range.timescales.is_some() {
                // The sum of the durations stays right.
                let duration = to_own(sample.time + u64::from(sample.duration)) - to_own(sample.time);
                new.duration = u32::try_from(duration.min(MAX_SAMPLE_DURATION)).unwrap_or(0);
                let offset = to_own(sample.composition_offset.unsigned_abs().into());
                let offset = i32::try_from(offset).unwrap_or(i32::MAX);
                new.composition_offset = offset * sample.composition_offset.signum();
            }
            let offset = i64::from(new.composition_offset).saturating_add(range.composition_shift);
            let limit = |limit: i32| i64::from(limit);
            let offset = offset.clamp(limit(i32::MIN), limit(i32::MAX));
            new.composition_offset = i32::try_from(offset).unwrap_or(0);
            if !self.push(new) {
                return;
            }
        }
    }

    /// Shows all the samples later.
    pub(crate) fn delay(&mut self, by: u32) {
        if by == 0 {
            return;
        }
        if self.offsets.is_empty() {
            self.offsets = vec![OffsetRun {
                count: self.len(),
                offset: 0,
            }];
        }
        for run in &mut self.offsets {
            run.offset = run.offset.saturating_add_unsigned(by);
        }
    }

    /// Adds the composition offset of a sample. The ones before have none if this is the first run.
    fn push_offset(&mut self, previous: u32, offset: i32) {
        if self.offsets.is_empty() && previous > 0 {
            self.offsets.push(OffsetRun {
                count: previous,
                offset: 0,
            });
        }
        match self.offsets.last_mut() {
            Some(run) if run.offset == offset => run.count += 1,
            _ => self.offsets.push(OffsetRun { count: 1, offset }),
        }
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
        self.push_duration(u32::try_from(extended).unwrap_or(duration).max(duration));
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

    /// Duration of each sample.
    pub(crate) fn durations(&self) -> impl Iterator<Item = u32> + '_ {
        let count = |run: &Run| usize::try_from(run.count).unwrap_or(usize::MAX);
        self.runs
            .iter()
            .flat_map(move |run| std::iter::repeat(run.duration).take(count(run)))
    }

    /// Numbers of the key frames, starting at 1, or `None` if all the samples are key frames.
    pub(crate) fn keyframes(&self) -> Option<&[u32]> {
        self.keyframes.as_deref()
    }

    /// Composition offsets, or nothing if they are all zero.
    pub(crate) fn offsets(&self) -> &[OffsetRun] {
        &self.offsets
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
        let Some(keyframes) = &self.keyframes else {
            return (!self.is_empty()).then(|| started.saturating_sub(1));
        };
        let after = keyframes.partition_point(|number| *number <= started);
        keyframes.get(after.saturating_sub(1)).map(|number| number - 1)
    }

    /// Returns the position of the key frame that comes before a sample, or after it.
    pub(crate) fn find_other_keyframe(&self, position: u32, is_before: bool) -> Option<u32> {
        let Some(keyframes) = &self.keyframes else {
            let other = if is_before {
                position.checked_sub(1)
            } else {
                position.checked_add(1)
            };
            return other.filter(|other| *other < self.len());
        };
        let found = if is_before {
            keyframes.partition_point(|number| *number <= position).checked_sub(1)?
        } else {
            keyframes.partition_point(|number| *number <= position.saturating_add(1))
        };
        keyframes.get(found).map(|number| number - 1)
    }

    /// Makes the last sample end at `time`, if it starts before.
    pub(crate) fn set_end(&mut self, time: u64) {
        let Some(run) = self.runs.last_mut() else {
            return;
        };
        let start = self.duration - u64::from(run.duration);
        let Some(duration) = time.checked_sub(start) else {
            return;
        };
        run.count -= 1;
        if run.count == 0 {
            self.runs.pop();
        }
        self.duration = start;
        self.push_duration(u32::try_from(duration.min(MAX_SAMPLE_DURATION)).unwrap_or(0));
    }

    /// Returns when the first sample that is shown starts. It can be negative.
    pub(crate) fn presentation_start(&self) -> i64 {
        let lowest = i64::from(self.lowest_offset());
        let mut cursor = SampleCursor::default();
        let mut start = i64::MAX;
        while let Some(sample) = cursor.next(self) {
            let time = i64::try_from(sample.time).unwrap_or(i64::MAX);
            if time.saturating_add(lowest) >= start {
                break;
            }
            start = start.min(time.saturating_add(sample.composition_offset.into()));
        }
        if start == i64::MAX {
            return 0;
        }
        start
    }

    /// Returns when the last sample that is shown ends.
    pub(crate) fn presentation_end(&self) -> u64 {
        if self.offsets.is_empty() {
            return self.duration;
        }
        // Only the end of each run of durations and offsets can be the last one.
        let (mut time, mut end) = (0u64, 0u64);
        let mut offsets = self.offsets.iter().copied();
        let mut current = OffsetRun { count: 0, offset: 0 };
        for run in &self.runs {
            let mut left = run.count;
            while left > 0 {
                if current.count == 0 {
                    current = offsets.next().unwrap_or(OffsetRun {
                        count: u32::MAX,
                        offset: 0,
                    });
                    continue;
                }
                let count = left.min(current.count);
                time += u64::from(count) * u64::from(run.duration);
                end = end.max(time.saturating_add_signed(current.offset.into()));
                left -= count;
                current.count -= count;
            }
        }
        end
    }

    /// Returns the lowest composition offset, or zero if they are all positive.
    pub(crate) fn lowest_offset(&self) -> i32 {
        self.offsets.iter().map(|run| run.offset).min().unwrap_or(0).min(0)
    }

    /// What each sample tells about the others that it needs, or nothing if this is not known.
    pub(crate) fn dependencies(&self) -> &[u8] {
        &self.dependencies
    }

    /// Total duration.
    pub(crate) fn duration(&self) -> u64 {
        self.duration
    }

    /// Total size of the samples.
    pub(crate) fn data_len(&self) -> u64 {
        self.data_len
    }

    /// Returns the chunks from the one that starts with the sample at `position`.
    pub(crate) fn chunks_from(&self, position: u32) -> impl Iterator<Item = &Chunk> {
        let mut left = self.len().saturating_sub(position);
        let after = self.chunks.iter().rev().take_while(|chunk| {
            let is_after = left > 0;
            left = left.saturating_sub(chunk.sample_count);
            is_after
        });
        let first = self.chunks.len() - after.count();
        self.chunks[first..].iter()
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
    offset_run: usize,
    samples_in_offset_run: u32,
    keyframe: usize,
    time: u64,
}

impl SampleCursor {
    /// Returns the cursor before the sample at `position`, which starts at 0.
    pub(crate) fn at(index: &SampleIndex, position: u32) -> Self {
        let keyframes = index.keyframes().unwrap_or_default();
        let mut cursor = Self {
            keyframe: keyframes.partition_point(|number| *number <= position),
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
        for run in &index.offsets {
            cursor.samples_in_offset_run = rest.min(run.count);
            if rest <= run.count {
                break;
            }
            rest -= run.count;
            cursor.offset_run += 1;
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

    /// Returns the position of the next sample, which starts at 0.
    pub(crate) fn position(&self) -> u32 {
        u32::try_from(self.sample).unwrap_or(u32::MAX)
    }

    /// Returns whether there is no next sample.
    pub(crate) fn is_at_end(&self, index: &SampleIndex) -> bool {
        self.sample >= index.sizes.len()
    }

    /// Returns the next sample of `index`, which must always be the same one.
    pub(crate) fn next(&mut self, index: &SampleIndex) -> Option<Sample> {
        let len = *index.sizes.get(self.sample)?;
        let dependencies = index.dependencies.get(self.sample).copied().unwrap_or(0);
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

        let mut composition_offset = 0;
        if let Some(mut offsets) = index.offsets.get(self.offset_run) {
            if self.samples_in_offset_run == offsets.count {
                self.offset_run += 1;
                self.samples_in_offset_run = 0;
                offsets = index.offsets.get(self.offset_run)?;
            }
            self.samples_in_offset_run += 1;
            composition_offset = offsets.offset;
        }

        let is_keyframe = match &index.keyframes {
            None => true,
            Some(keyframes) => {
                let next = keyframes.get(self.keyframe);
                let is_next = next.is_some_and(|number| usize::try_from(*number).ok() == Some(self.sample));
                self.keyframe += usize::from(is_next);
                is_next
            }
        };
        Some(Sample {
            offset,
            len,
            time,
            duration: run.duration,
            composition_offset,
            is_keyframe,
            dependencies,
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
                let composition_offset = [0, 0, 5, 5, -3, 0, 0][number % 7];
                assert!(index.push(NewSample {
                    len,
                    duration,
                    composition_offset,
                    is_keyframe,
                    dependencies: 0,
                }));
                samples.push(Sample {
                    offset,
                    len,
                    time,
                    duration,
                    composition_offset,
                    dependencies: 0,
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

    #[test]
    fn the_key_frames_around_a_sample_are_found() {
        let (index, samples) = index();
        for position in 0..samples.len() {
            let is_keyframe = |sample: &Sample| sample.is_keyframe;
            let before = samples[..position].iter().rposition(is_keyframe);
            let after = samples[position + 1..].iter().position(is_keyframe);
            let found = [true, false].map(|is_before| {
                let number = u32::try_from(position).expect("there are few samples");
                let found = index.find_other_keyframe(number, is_before);
                found.map(|position| position as usize)
            });
            assert_eq!(found, [before, after.map(|after| position + 1 + after)], "{position}");
        }
    }

    #[test]
    fn a_track_of_key_frames_needs_no_list() {
        let mut index = SampleIndex::default();
        assert_eq!(index.find_keyframe(0), None);
        index.push_chunk(0, 0);
        for _ in 0..5 {
            assert!(index.push_sample(1, 10, true));
        }
        assert_eq!(index.keyframes(), None);
        assert_eq!(
            [0, 9, 10, 1000].map(|time| index.find_keyframe(time)),
            [0, 0, 1, 4].map(Some)
        );
        assert_eq!(index.find_other_keyframe(4, false), None);
        assert_eq!(index.find_other_keyframe(4, true), Some(3));
        assert!(SampleCursor::at(&index, 3)
            .next(&index)
            .is_some_and(|sample| sample.is_keyframe));
        assert!(index.push_sample(1, 10, false) && index.push_sample(1, 10, true));
        assert_eq!(index.keyframes(), Some(&[1, 2, 3, 4, 5, 7][..]));
    }

    #[test]
    fn the_last_sample_can_end_at_another_time() {
        let mut index = SampleIndex::default();
        index.set_end(5);
        index.push_chunk(0, 0);
        assert!(index.push_sample(1, 10, true) && index.push_sample(1, 10, true));
        for (end, expected) in [
            (25, 25),
            (12, 12),
            (10, 10),
            (9, 10),
            (u64::MAX, 10 + MAX_SAMPLE_DURATION),
        ] {
            index.set_end(end);
            assert_eq!(index.duration(), expected);
        }
        assert_eq!(index.len(), 2);
    }
}
