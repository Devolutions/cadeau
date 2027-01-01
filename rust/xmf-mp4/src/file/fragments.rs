//! Divides the packets into fragments, which have their own index.

use std::io::{Read, Seek, Write};

use super::encode::{encode_file_type, encode_fragment, FragmentPart, OutputMovie, OutputTrack};
use super::encryption::{Change, OutputAuxiliary};
use super::movie::{Contents, DataCopy, Inputs, MovieTrack, WriteError};
use super::order::{NextPacket, Position};
use super::{Edit, MediaKind};
use crate::boxes::FourCc;
use crate::index::{NewSample, Sample, SampleIndex};
use crate::movie::rescale;

/// Duration of the fragments of a file without a video, unless they must be longer.
const DEFAULT_DURATION_NS: i64 = 1_000_000_000;

/// How the times of a track are written with fragments.
#[derive(Debug, Clone)]
pub(super) struct Schedule {
    /// When the first packet is decoded.
    pub(super) start: u64,
    pub(super) edits: Vec<Edit>,
}

/// Packets that follow each other, with their index.
#[derive(Debug)]
pub(super) struct Fragment {
    /// The boxes that come before the data.
    header: Vec<u8>,
    /// When the first packet of the first track is decoded, in units of the track.
    start: u64,
    /// The position of the track, and that of the packet in it.
    samples: Vec<(usize, u32, Sample)>,
}

/// Divides the packets of some tracks.
#[derive(Debug)]
pub(super) struct Fragmenter<'a> {
    contents: &'a Contents,
    schedules: Vec<Schedule>,
    min_duration_ns: i64,
    /// The track whose key frames start the fragments.
    main: Option<usize>,
    /// The only track to write, or nothing for all of them.
    selected: Option<usize>,
    positions: Vec<Position>,
    /// How many packets of each track are already in a fragment.
    numbers: Vec<u32>,
    changes: Vec<Option<Change<'a>>>,
    auxiliaries: Vec<OutputAuxiliary<'a>>,
    sequence_number: u32,
    data: DataCopy,
}

impl Schedule {
    /// Returns how to write a track of a file whose times are in units of 1/`timescale` second.
    ///
    /// Many players do not support times without a packet in the edit list, so the packets start later instead. The last part lasts
    /// up to the end of the fragments.
    fn new(track: &MovieTrack, timescale: u32) -> Self {
        let edits = &track.track.edits;
        let gaps = edits.iter().take_while(|edit| edit.media_time.is_none()).count();
        let (gaps, others) = edits.split_at(gaps);
        let gap = gaps.iter().fold(0u64, |sum, edit| sum.saturating_add(edit.duration));
        let start = rescale(gap, timescale, track.track.timescale);
        let mut edits = others.to_vec();
        if let [Edit {
            duration,
            media_time: Some(time),
            ..
        }] = &mut edits[..]
        {
            let end = track.index.presentation_end();
            let full = rescale(end.saturating_sub(*time), track.track.timescale, timescale);
            if *duration >= full {
                *duration = 0;
                if *time == 0 {
                    edits.clear();
                }
            }
        }
        Self { start, edits }
    }
}

impl Fragment {
    /// Returns when the first packet is decoded, in units of its track.
    pub(super) fn start(&self) -> u64 {
        self.start
    }

    /// Returns the size of the index and of the data.
    pub(super) fn len(&self) -> u64 {
        let data_len: u64 = self.samples.iter().map(|(_, _, sample)| u64::from(sample.len)).sum();
        self.header.len() as u64 + data_len
    }

    /// Returns how long all the packets last, in units of their track. It is for fragments with a single track.
    pub(super) fn duration(&self) -> u64 {
        self.samples
            .iter()
            .map(|(_, _, sample)| u64::from(sample.duration))
            .sum()
    }

    pub(super) fn starts_with_keyframe(&self) -> bool {
        self.samples.first().is_some_and(|(_, _, sample)| sample.is_keyframe)
    }
}

impl<'a> Fragmenter<'a> {
    /// Divides all the tracks. The fragments start with a key frame of the first video.
    pub(super) fn new(contents: &'a Contents, min_duration_ns: u64) -> Self {
        let timescale = contents.info.timescale;
        let is_main = |track: &MovieTrack| track.track.kind == MediaKind::Video && !track.index.is_empty();
        Self {
            contents,
            schedules: contents
                .tracks
                .iter()
                .map(|track| Schedule::new(track, timescale))
                .collect(),
            min_duration_ns: i64::try_from(min_duration_ns).unwrap_or(i64::MAX),
            main: contents.tracks.iter().position(is_main),
            selected: None,
            positions: contents.positions(),
            numbers: vec![0; contents.tracks.len()],
            changes: contents.changes(),
            auxiliaries: contents
                .tracks
                .iter()
                .map(|track| contents.output_auxiliary(track))
                .collect(),
            sequence_number: 0,
            data: DataCopy::default(),
        }
    }

    /// Divides a single track, whose fragments also have a single sample entry each.
    pub(super) fn for_track(contents: &'a Contents, track: usize, min_duration_ns: u64) -> Self {
        let mut fragmenter = Self::new(contents, min_duration_ns);
        fragmenter.selected = Some(track);
        fragmenter.main = Some(track).filter(|track| contents.tracks[*track].track.kind == MediaKind::Video);
        for (number, position) in fragmenter.positions.iter_mut().enumerate() {
            position.is_disabled = number != track;
        }
        fragmenter
    }

    /// Encodes the start of the file.
    pub(super) fn encode_start(&self) -> Result<Vec<u8>, WriteError> {
        let contents = self.contents;
        let timescale = contents.info.timescale;
        let empty = SampleIndex::default();
        let is_selected = |number: usize| self.selected.map_or(true, |selected| selected == number);
        let tracks = contents.tracks.iter().zip(&self.schedules).enumerate();
        let tracks = tracks.filter(|(number, _)| is_selected(*number)).map(|(_, pair)| pair);
        let ends = tracks.clone().map(|(track, schedule)| {
            let end = track.index.presentation_end().saturating_add(schedule.start);
            rescale(end, track.track.timescale, timescale)
        });
        let fragmented_duration = Some(ends.max().unwrap_or(0));
        let tracks = tracks.map(|(track, schedule)| OutputTrack {
            track: &track.track,
            entries: contents.output_entries(track),
            index: &empty,
            chunks: &[],
            edits: &schedule.edits,
            grouping: None,
            group_descriptions: contents.output_group_descriptions(track),
            groups: Vec::new(),
            auxiliary: OutputAuxiliary::None,
        });
        let movie = OutputMovie {
            info: &contents.info,
            fragmented_duration,
            tracks: tracks.collect(),
            extras: contents.output_extras(),
            position: 0,
        };
        let index = movie.encode().ok_or(WriteError::TooLarge)?;
        // The first one is what positions from the start of a fragment need.
        const BRANDS: [FourCc; 3] = [*b"iso6", *b"cmfc", *b"dash"];

        // The other ones are for files that each have the packets of one track.
        let brands = match self.selected {
            None => &BRANDS[..1],
            Some(_) => &BRANDS[..],
        };
        let mut start = encode_file_type(&contents.info, brands);
        start.extend_from_slice(&index);
        Ok(start)
    }

    /// Returns when the next fragment ends, or nothing if there is no packet left.
    fn next_end(&mut self) -> Option<i64> {
        let Self {
            contents,
            positions,
            main,
            ..
        } = self;
        let waiting = contents.tracks.iter().zip(&mut *positions);
        let waiting = waiting.filter_map(|(track, position)| Some(position.peek(&track.track, &track.index)?.time_ns));
        let start_ns = waiting.min()?;
        let next_ns = start_ns.saturating_add(self.min_duration_ns);
        // The fragment ends where the next one can start. It has at least one packet.
        let without_video = next_ns.max(start_ns.saturating_add(DEFAULT_DURATION_NS));
        let end_of = |main: usize| {
            if positions[main].next?.time_ns >= without_video {
                return None;
            }
            let MovieTrack { track, index, .. } = &contents.tracks[main];
            let keyframe = positions[main].next_keyframe(track, index, next_ns.max(start_ns.saturating_add(1)));
            Some(keyframe.unwrap_or(i64::MAX))
        };
        Some(main.and_then(end_of).unwrap_or(without_video))
    }

    /// Returns the next fragment, or nothing at the end.
    pub(super) fn next(&mut self) -> Result<Option<Fragment>, WriteError> {
        let Some(end) = self.next_end() else {
            return Ok(None);
        };
        self.sequence_number = self.sequence_number.checked_add(1).ok_or(WriteError::TooLarge)?;
        let contents = self.contents;
        let mut parts: Vec<FragmentPart<'_>> = Vec::new();
        let mut samples = Vec::new();
        for (number, track) in contents.tracks.iter().enumerate() {
            let start = self.schedules[number].start;
            let first_part = parts.len();
            let mut count = 0;
            while let Some(NextPacket { sample, .. }) = self.positions[number]
                .peek(&track.track, &track.index)
                .filter(|next| next.time_ns < end || end == i64::MAX)
            {
                let is_new = parts[first_part..]
                    .last()
                    .map_or(true, |part| part.entry != sample.description);
                if is_new {
                    if self.selected.is_some() && parts.len() > first_part {
                        break;
                    }
                    parts.push(FragmentPart {
                        track_id: track.track.id,
                        start: sample.time.saturating_add(start),
                        entry: sample.description,
                        samples: Vec::new(),
                        grouping: contents.output_grouping(track),
                        groups: Vec::new(),
                        auxiliary: Vec::new(),
                    });
                }
                self.positions[number].next = None;
                let position = self.numbers[number] + count;
                count += 1;
                if let Some(part) = parts.last_mut() {
                    part.samples.push(NewSample::from(&sample));
                    part.auxiliary.extend(self.auxiliaries[number].get(position, &sample));
                }
                samples.push((number, position, sample));
            }
            for part in &mut parts[first_part..] {
                let count = u32::try_from(part.samples.len()).unwrap_or(u32::MAX);
                part.groups = contents.output_groups(track, self.numbers[number], count);
                self.numbers[number] += count;
            }
        }
        let header = encode_fragment(self.sequence_number, &parts).ok_or(WriteError::TooLarge)?;
        let start = parts.first().map_or(0, |part| part.start);
        Ok(Some(Fragment { header, start, samples }))
    }

    /// Writes the index and the data of a fragment.
    pub(super) fn write<R: Read + Seek>(
        &mut self,
        fragment: &Fragment,
        inputs: &mut Inputs<R>,
        output: &mut impl Write,
    ) -> Result<(), WriteError> {
        output.write_all(&fragment.header).map_err(WriteError::Write)?;
        for (track, number, sample) in &fragment.samples {
            let change = self.changes[*track].as_ref();
            self.data.push(sample, *number, change, inputs, output)?;
        }
        self.data.finish(inputs, output)
    }
}

impl Contents {
    pub(super) fn write_fragments<R: Read + Seek>(
        &self,
        inputs: &mut Inputs<R>,
        output: &mut impl Write,
        min_duration_ns: u64,
    ) -> Result<(), WriteError> {
        let mut fragmenter = Fragmenter::new(self, min_duration_ns);
        output
            .write_all(&fragmenter.encode_start()?)
            .map_err(WriteError::Write)?;
        while let Some(fragment) = fragmenter.next()? {
            fragmenter.write(&fragment, inputs, output)?;
        }
        Ok(())
    }
}
