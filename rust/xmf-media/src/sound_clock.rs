//! The times of decoded sound: what to remove from its start and its end, and where it is in the file.

use crate::Sound;

const SECOND: u64 = 1_000_000_000;

/// WebM files round the times to 1 ms, so two times can be the same when they differ by a little more than half of it.
const TIME_PRECISION: u64 = 1_000_000;

/// Counts the samples of a stream.
///
/// The times of the packets are rounded, and the packets of a block with several ones all have the time of the first. So the
/// number of samples is used as long as it agrees with the times: it is more exact, and gives a sound without holes.
#[derive(Debug)]
pub(crate) struct SoundClock {
    /// Samples per second.
    rate: u64,
    /// Sound to remove from the start of the stream, in nanoseconds.
    delay: u64,
    /// The first sample of the stream, since the time 0, when the sound starts later than the file. Otherwise, or when it is not
    /// known, this is 0.
    start: u64,
    /// No packet was decoded yet, so the next one is the first of the stream.
    is_new: bool,
    /// The last packet, if there was one since the start or the last seek.
    last: Option<Last>,
    /// Where the next packet can also be, in samples since the time 0.
    others: [Option<u64>; 2],
}

#[derive(Debug)]
struct Last {
    /// Time of the packet in the file.
    time: u64,
    /// The first sample after it, since the time 0.
    end: u64,
}

impl SoundClock {
    /// `rate` cannot be 0.
    pub(crate) fn new(rate: u64, delay: u64) -> Self {
        Self {
            rate,
            delay,
            start: 0,
            is_new: true,
            last: None,
            others: [None; 2],
        }
    }

    /// Forgets where the next packet is, after a hole or before a seek.
    pub(crate) fn forget(&mut self) {
        // The next packet can be anywhere.
        self.is_new = false;
        self.last = None;
        self.others = [None; 2];
    }

    /// Tells that the last packet has more samples, which were not decoded.
    #[cfg_attr(not(feature = "vorbis"), allow(dead_code))]
    pub(crate) fn skip(&mut self, len: usize) {
        if let Some(last) = &mut self.last {
            last.end = last.end.saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
        }
    }

    /// Tells where the next packet can also be, if the last one was the first of a stream without a delay. The time chooses.
    #[cfg_attr(not(feature = "vorbis"), allow(dead_code))]
    pub(crate) fn skip_less(&mut self, lengths: [usize; 2]) {
        if self.delay == 0 && self.last.as_ref().is_some_and(|last| last.time == 0) {
            self.others = lengths.map(|len| u64::try_from(len).ok());
        }
    }

    /// Returns the nearest number of samples.
    fn to_samples(&self, time: u64) -> u64 {
        let samples = (u128::from(time) * u128::from(self.rate) + u128::from(SECOND / 2)) / u128::from(SECOND);
        u64::try_from(samples).unwrap_or(u64::MAX)
    }

    fn to_time(&self, samples: u64) -> u64 {
        let time = u128::from(samples) * u128::from(SECOND) / u128::from(self.rate);
        u64::try_from(time).unwrap_or(u64::MAX)
    }

    /// Moves what must stay of a packet to the start of `out`. The packet has `len` samples of each channel, and the first one is
    /// at `time` in the file. `discard_padding` is as in WebM.
    pub(crate) fn trim<S: Copy>(
        &mut self,
        out: &mut [S],
        channels: usize,
        len: usize,
        time: u64,
        discard_padding: i64,
    ) -> Sound {
        let len_u64 = u64::try_from(len).unwrap_or(u64::MAX);

        let delay = self.to_samples(self.delay);
        let distance = |position: &u64| self.to_time(*position).abs_diff(time);
        let end = self.last.as_ref().map(|last| last.end);
        let nearest = end
            .into_iter()
            .chain(self.others.into_iter().flatten())
            .min_by_key(distance);
        let is_same_block = self.last.as_ref().is_some_and(|last| last.time == time);
        let position = nearest
            .filter(|position| distance(position) <= TIME_PRECISION)
            .or_else(|| end.filter(|_| is_same_block))
            .unwrap_or_else(|| self.to_samples(time));
        self.last = Some(Last {
            time,
            end: position.saturating_add(len_u64),
        });
        self.others = [None; 2];

        if self.is_new {
            // With less than a packet, there can be another one before the time 0, which the file or its reader left out: the edit
            // list of an MP4 file can do this. This packet then has sound from its start, which must not be lost.
            self.start = if position < len_u64 { 0 } else { position };
            self.is_new = false;
        } else if position < self.start {
            // The first packet was not the start of the stream.
            self.start = 0;
        }
        let too_early = self.start.saturating_add(delay).saturating_sub(position);
        let padding = self.to_samples(discard_padding.unsigned_abs());
        let (at_start, at_end) = if discard_padding < 0 {
            (padding, 0)
        } else {
            (0, padding)
        };
        let from = too_early.max(at_start).min(len_u64);
        let kept = (len_u64 - from).saturating_sub(at_end);
        let [from_index, kept] = [from, kept].map(|count| usize::try_from(count).unwrap_or(0));
        out.copy_within(from_index * channels..(from_index + kept) * channels, 0);
        Sound {
            len: kept,
            start_ns: self.to_time(position.saturating_add(from).saturating_sub(delay)),
        }
    }
}
