//! Reads the fragments of a file.

use std::io::{Read, Seek};

use super::source::{Element, Source};
use super::tables::{push_groups, signed};
use super::{Description, Grouping, ParseError, Pushed, Result, Rules, TrackSamples};
use crate::boxes::kind;
use crate::index::NewSample;
use crate::movie::DELTA_SAMPLE_FLAGS;

/// Flag of the samples where a player cannot start.
const IS_NOT_KEYFRAME: u32 = 0x1_0000;

/// Largest size of a box of a fragment that is kept.
const MAX_KEPT_LEN: u64 = 64 * 1024;

/// Values of the samples that do not have their own.
#[derive(Debug, Clone, Copy)]
pub(super) struct FragmentDefaults {
    /// Starts at 1.
    description: u32,
    duration: u32,
    len: u32,
    flags: u32,
}

impl FragmentDefaults {
    /// Those of a track for which the file has none.
    pub(super) const NONE: Self = Self {
        description: 1,
        duration: 0,
        len: 0,
        flags: DELTA_SAMPLE_FLAGS,
    };
}

/// Reads the defaults of the tracks from an `mvex`.
pub(crate) fn read_defaults<R: Read + Seek>(
    source: &mut Source<R>,
    parent: Element,
    movie: &mut impl Description,
) -> Result<()> {
    source.for_each_child(parent.start, parent.end, |source, element| {
        if element.kind == kind::TREX {
            element.check_len(24)?;
            let [_, id, description, duration, len, flags] = read_integers(source, element.start)?;
            if let Some(track) = movie.track_mut(id) {
                track.defaults = Some(FragmentDefaults {
                    description,
                    duration,
                    len,
                    flags,
                });
            }
        }
        Ok(())
    })
}

fn read_integers<R: Read + Seek, const N: usize>(source: &mut Source<R>, offset: u64) -> Result<[u32; N]> {
    let mut values = [0; N];
    let mut position = offset;
    for value in &mut values {
        *value = source.read_u32(position)?;
        position += 4;
    }
    Ok(values)
}

/// Adds the samples of a `moof` to a movie. Those whose data is not in the file are ignored.
pub(super) fn read_fragment<R: Read + Seek>(
    source: &mut Source<R>,
    fragment: Element,
    movie: &mut impl Description,
) -> Result<()> {
    // Without another position, the data of a track follows the one of the previous track.
    let mut next = fragment.offset;
    source.for_each_child(fragment.start, fragment.end, |source, element| {
        match element.kind {
            kind::TRAF => next = read_track_fragment(source, element, fragment.offset, next, movie)?,
            kind::PSSH if element.len() <= MAX_KEPT_LEN => {
                let mut bytes = Vec::new();
                source.read_to(element.offset, element.end - element.offset, &mut bytes)?;
                movie.keep_box(bytes);
            }
            _ => {}
        }
        Ok(())
    })
}

/// Reads the optional fields of a box, one after the other.
struct Fields<'source, R> {
    source: &'source mut Source<R>,
    element: Element,
    flags: u32,
    position: u64,
}

impl<R: Read + Seek> Fields<'_, R> {
    /// Reads a field of 32 bits if `flag` is set.
    fn next(&mut self, flag: u32) -> Result<Option<u32>> {
        if self.flags & flag == 0 {
            return Ok(None);
        }
        let position = self.position;
        self.position += 4;
        self.element.check_len(self.position)?;
        self.source.read_u32(self.element.start + position).map(Some)
    }
}

/// Reads a `traf`, whose data can start at `next`. Returns where the data of the next one can start.
fn read_track_fragment<R: Read + Seek>(
    source: &mut Source<R>,
    parent: Element,
    fragment_offset: u64,
    next: u64,
    movie: &mut impl Description,
) -> Result<u64> {
    const HAS_BASE_OFFSET: u32 = 0x1;
    const HAS_DESCRIPTION: u32 = 0x2;
    const HAS_DURATION: u32 = 0x8;
    const HAS_LEN: u32 = 0x10;
    const HAS_FLAGS: u32 = 0x20;
    const STARTS_AT_FRAGMENT: u32 = 0x2_0000;

    let [header, time] = source.find_children(parent, [kind::TFHD, kind::TFDT])?;
    let header = header.ok_or_else(|| ParseError::invalid(parent.offset, "a fragment has no header"))?;
    let (_, flags) = source.read_version(header)?;
    header.check_len(8)?;
    let track_id = source.read_u32(header.start + 4)?;
    let Some(track) = movie.track_mut(track_id) else {
        return Ok(next);
    };
    let Some(mut defaults) = track.defaults else {
        return Ok(next);
    };
    let mut fields = Fields {
        source,
        element: header,
        flags,
        position: 8,
    };
    let mut base = if flags & STARTS_AT_FRAGMENT == 0 && track.rules == Rules::Any {
        next
    } else {
        fragment_offset
    };
    if let (Some(high), Some(low)) = (fields.next(HAS_BASE_OFFSET)?, fields.next(HAS_BASE_OFFSET)?) {
        base = u64::from(high) << 32 | u64::from(low);
    }
    let description = fields.next(HAS_DESCRIPTION)?.unwrap_or(defaults.description);
    defaults.duration = fields.next(HAS_DURATION)?.unwrap_or(defaults.duration);
    defaults.len = fields.next(HAS_LEN)?.unwrap_or(defaults.len);
    defaults.flags = fields.next(HAS_FLAGS)?.unwrap_or(defaults.flags);

    let description = track.check_description(description, header.offset)?;

    if let Some(element) = time {
        let is_large = source.read_version(element)?.0 == 1;
        element.check_len(if is_large { 12 } else { 8 })?;
        let start = if is_large {
            source.read_u64(element.start + 4)?
        } else {
            source.read_u32(element.start + 4)?.into()
        };
        // The last sample lasts until this one. Times are relative to the first fragment.
        let start = start.saturating_sub(*track.first_time.get_or_insert(start));
        if track.rules == Rules::Recording {
            let missing = start.saturating_sub(track.index.duration());
            track.index.extend_last_sample(missing);
        } else {
            // It can also be shorter: otherwise, small differences would add up.
            track.index.set_end(start);
        }
    }

    let first = track.index.len();
    let mut offset = base;
    let mut is_complete = true;
    source.for_each_child(parent.start, parent.end, |source, element| {
        if element.kind == kind::TRUN && is_complete {
            let run = Run {
                base,
                start: offset,
                description,
            };
            let end = read_run(source, element, run, defaults, track)?;
            is_complete = end.is_some();
            offset = end.unwrap_or(offset);
        }
        Ok(())
    })?;
    track.read_groups(source, parent, first, true)?;
    track.read_auxiliary(source, parent, base, first)?;
    Ok(offset)
}

/// Where the samples of a run are.
#[derive(Debug, Clone, Copy)]
struct Run {
    /// What the offset of a run is relative to.
    base: u64,
    /// Position of the samples when the run has no offset.
    start: u64,
    description: u32,
}

/// Reads the samples of a `trun`. Returns the end of their data, or `None` if some of it is not in the file.
fn read_run<R: Read + Seek>(
    source: &mut Source<R>,
    element: Element,
    run: Run,
    defaults: FragmentDefaults,
    track: &mut TrackSamples,
) -> Result<Option<u64>> {
    const HAS_DATA_OFFSET: u32 = 0x1;
    const HAS_FIRST_SAMPLE_FLAGS: u32 = 0x4;
    const HAS_DURATIONS: u32 = 0x100;
    const HAS_LENS: u32 = 0x200;
    const HAS_FLAGS: u32 = 0x400;
    const HAS_COMPOSITION_OFFSETS: u32 = 0x800;

    let (_, flags) = source.read_version(element)?;
    element.check_len(8)?;
    let sample_count = source.read_u32(element.start + 4)?;
    let mut fields = Fields {
        source,
        element,
        flags,
        position: 8,
    };
    let mut offset = match fields.next(HAS_DATA_OFFSET)? {
        Some(data_offset) => {
            // The offset is signed.
            run.base
                .checked_add_signed(signed(data_offset).into())
                .ok_or_else(|| ParseError::invalid(element.offset, "a fragment has an invalid offset"))?
        }
        None => run.start,
    };
    let first_flags = fields.next(HAS_FIRST_SAMPLE_FLAGS)?;

    track.has_fragments = true;
    track.index.push_chunk(offset, run.description);
    if flags & (HAS_DURATIONS | HAS_LENS) == 0 && defaults.duration == 1 {
        let grouping = track.grouping.filter(|grouping| {
            let Grouping { unit_len, unit_samples } = *grouping;
            (unit_len, unit_samples) == (defaults.len, 1)
        });
        if let Some(grouping) = grouping {
            let pushed = push_groups(fields.source, track, grouping, offset, sample_count)?;
            let len = u64::from(sample_count) * u64::from(defaults.len);
            return Ok((pushed == Pushed::Added).then_some(offset + len));
        }
    }
    // This ends: each sample either has fields in the box, or is a different part of the file.
    for number in 0..sample_count {
        let duration = fields.next(HAS_DURATIONS)?.unwrap_or(defaults.duration);
        let len = fields.next(HAS_LENS)?.unwrap_or(defaults.len);
        let sample_flags = fields.next(HAS_FLAGS)?;
        let sample_flags = match first_flags {
            Some(flags) if number == 0 => flags,
            _ => sample_flags.unwrap_or(defaults.flags),
        };
        let composition_offset = fields.next(HAS_COMPOSITION_OFFSETS)?.unwrap_or(0);
        let [first_byte, second_byte, ..] = sample_flags.to_be_bytes();
        let sample = NewSample {
            len,
            duration,
            composition_offset: signed(composition_offset),
            is_keyframe: sample_flags & IS_NOT_KEYFRAME == 0,
            // The same bits as in the tables.
            dependencies: match track.rules {
                Rules::Recording => 0,
                Rules::Any => first_byte << 4 | second_byte >> 4,
            },
        };
        if track.push_sample(fields.source, offset, sample)? == Pushed::OutOfFile {
            return Ok(None);
        }
        offset += u64::from(len);
    }
    Ok(Some(offset))
}
