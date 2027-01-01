//! Writes the boxes that describe any file.

use std::borrow::Cow;

use super::encryption::{OutputAuxiliary, SampleProtection};
use super::parse::EPOCH_DIFFERENCE;
use super::track::{language_code, pack_language};
use super::{Edit, MediaKind, MovieInfo, SampleEntry, Track};
use crate::boxes::{kind, put_box, put_full_box, put_u16, put_u32, put_u64, to_u32, FourCc, BOX_HEADER_LEN};
use crate::index::{Chunk, NewSample, SampleCursor, SampleIndex};
use crate::movie::{
    put_chunk_offsets, put_chunk_runs, put_dates, put_time, rescale, time_version, DELTA_SAMPLE_FLAGS, IDENTITY_MATRIX,
    KEY_SAMPLE_FLAGS, UNDETERMINED_LANGUAGE,
};
use crate::parse::{GroupDescriptions, GroupRuns, Grouping, HAS_SUBSAMPLES};

/// Main type of the files of QuickTime.
pub(super) const QUICKTIME: FourCc = *b"qt  ";

/// What a file tells about itself, and its tracks.
#[derive(Debug)]
pub(super) struct OutputMovie<'a> {
    pub(super) info: &'a MovieInfo,
    pub(super) tracks: Vec<OutputTrack<'a>>,
    /// Other boxes at the end of the `moov`.
    pub(super) extras: Cow<'a, [Vec<u8>]>,
    /// Present when the packets are in fragments: how long the longest track is, in units of the movie.
    pub(super) fragmented_duration: Option<u64>,
    /// Where the `moov` will be in the file.
    pub(super) position: u64,
}

/// A track, and where its packets are, unless they are in fragments.
#[derive(Debug)]
pub(super) struct OutputTrack<'a> {
    pub(super) track: &'a Track,
    /// Those of the track, or others when the encryption changes.
    pub(super) entries: Cow<'a, [SampleEntry]>,
    pub(super) index: &'a SampleIndex,
    pub(super) chunks: &'a [Chunk],
    pub(super) edits: &'a [Edit],
    pub(super) grouping: Option<Grouping>,
    pub(super) group_descriptions: Vec<&'a GroupDescriptions>,
    pub(super) groups: Vec<GroupRuns>,
    pub(super) auxiliary: OutputAuxiliary<'a>,
}

/// The packets of a track that are in a fragment.
#[derive(Debug)]
pub(super) struct FragmentPart<'a> {
    pub(super) track_id: u32,
    /// When the first one is decoded.
    pub(super) start: u64,
    /// Position of their sample entry.
    pub(super) entry: u32,
    pub(super) samples: Vec<NewSample>,
    pub(super) grouping: Option<Grouping>,
    pub(super) groups: Vec<GroupRuns>,
    /// What the encryption of each sample needs. Empty if they need nothing.
    pub(super) auxiliary: Vec<SampleProtection<'a>>,
}

/// Writes an `ftyp`.
///
/// It is the one of the file from which the tracks come, except for what is only true with fragments, or without them. `added` are the types
/// that it also has, unless it is a QuickTime file.
pub(super) fn encode_file_type(info: &MovieInfo, added: &[FourCc]) -> Vec<u8> {
    let is_kept = |brand: &FourCc| {
        let is_for_segments =
            brand.starts_with(b"cmf") || matches!(brand, b"dash" | b"msdh" | b"msix" | b"lmsg" | b"hlsf" | b"risx");
        !is_for_segments
    };
    let major = match info.major_brand {
        None => QUICKTIME,
        Some(brand) if is_kept(&brand) => brand,
        Some(_) => *b"isom",
    };
    let mut compatible: Vec<_> = info.compatible_brands.iter().copied().filter(is_kept).collect();
    if major == QUICKTIME && compatible.is_empty() {
        compatible.push(QUICKTIME);
    }
    for brand in added.iter().filter(|_| major != QUICKTIME) {
        if !compatible.contains(brand) {
            compatible.push(*brand);
        }
    }
    let mut bytes = Vec::new();
    put_box(&mut bytes, kind::FTYP, |out| {
        out.extend_from_slice(&major);
        put_u32(out, 0x200);
        compatible.iter().for_each(|brand| out.extend_from_slice(brand));
    });
    bytes
}

/// Returns the seconds since 1904, or zero if the date is not known.
fn encode_date(date: Option<i64>) -> u64 {
    let seconds = date.and_then(|date| date.checked_add(EPOCH_DIFFERENCE));
    seconds.and_then(|seconds| u64::try_from(seconds).ok()).unwrap_or(0)
}

impl OutputMovie<'_> {
    /// Encodes the `moov`. Returns `None` if it is 4 GiB or more.
    pub(super) fn encode(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        put_box(&mut bytes, kind::MOOV, |out| {
            let is_fragmented = self.fragmented_duration.is_some();
            let timescale = self.info.timescale;
            let durations = self.tracks.iter().map(|track| track.duration(timescale));
            let duration = durations.max().filter(|_| !is_fragmented).unwrap_or(0);
            let date = encode_date(self.info.created);
            let version = time_version(duration.max(date));
            put_full_box(out, kind::MVHD, version, 0, |out| {
                put_dates(out, version, date);
                put_u32(out, timescale);
                put_time(out, version, duration);
                put_u32(out, 1 << 16); // Speed.
                put_u16(out, 1 << 8); // Volume.
                out.extend_from_slice(&[0; 10]);
                IDENTITY_MATRIX.iter().for_each(|value| put_u32(out, *value));
                out.extend_from_slice(&[0; 24]);
                let ids = self.tracks.iter().map(|track| track.track.id);
                put_u32(out, ids.max().unwrap_or(0).saturating_add(1)); // Next track.
            });
            for track in &self.tracks {
                put_box(out, kind::TRAK, |out| self.put_track(out, track));
            }
            if let Some(duration) = self.fragmented_duration {
                put_box(out, kind::MVEX, |out| {
                    let version = time_version(duration);
                    put_full_box(out, kind::MEHD, version, 0, |out| put_time(out, version, duration));
                    for track in &self.tracks {
                        put_full_box(out, kind::TREX, 0, 0, |out| {
                            put_u32(out, track.track.id);
                            put_u32(out, 1); // First sample entry.
                            put_u32(out, 0); // Duration.
                            put_u32(out, 0); // Size.
                            put_u32(out, 0); // Flags.
                        });
                    }
                });
            }
            self.extras.iter().for_each(|extra| out.extend_from_slice(extra));
        });
        u32::try_from(bytes.len()).is_ok().then_some(bytes)
    }

    fn put_track(&self, out: &mut Vec<u8>, output: &OutputTrack<'_>) {
        let is_quicktime = self.info.is_quicktime();
        let track = output.track;
        let duration = match self.fragmented_duration {
            Some(_) => 0,
            None => output.duration(self.info.timescale),
        };
        let date = encode_date(track.created);
        let version = time_version(duration.max(date));
        let flags = track.extras.flags | u32::from(track.is_enabled);
        put_full_box(out, kind::TKHD, version, flags, |out| {
            put_dates(out, version, date);
            put_u32(out, track.id);
            put_u32(out, 0);
            put_time(out, version, duration);
            out.extend_from_slice(&[0; 8]);
            out.extend_from_slice(&track.layer.to_be_bytes());
            put_u16(out, track.alternate_group);
            put_u16(out, track.volume);
            put_u16(out, 0);
            let matrix = track.display.matrix.iter();
            matrix.for_each(|value| out.extend_from_slice(&value.to_be_bytes()));
            put_u32(out, track.display.width);
            put_u32(out, track.display.height);
        });
        if !output.edits.is_empty() {
            put_box(out, kind::EDTS, |out| put_edits(out, output.edits));
        }
        self.put_references(out, track);
        put_box(out, kind::MDIA, |out| {
            put_media_header(out, track, output.index.duration(), is_quicktime);
            put_handler(out, track, is_quicktime);
            if let Some(language) = track.language.as_deref().filter(|name| pack_language(name).is_none()) {
                put_full_box(out, kind::ELNG, 0, 0, |out| {
                    out.extend_from_slice(language.as_bytes());
                    out.push(0);
                });
            }
            put_all(out, &track.extras.media);
            put_box(out, kind::MINF, |out| {
                put_information_header(out, track);
                put_box(out, kind::DINF, |out| {
                    put_full_box(out, kind::DREF, 0, 0, |out| {
                        const SAME_FILE: u32 = 1;
                        put_u32(out, 1);
                        put_full_box(out, kind::URL, 0, SAME_FILE, |_| {});
                    });
                });
                put_box(out, kind::STBL, |out| output.put_tables(out, self.position));
            });
        });
        put_all(out, &track.extras.track);
        if track.name.is_some() || !track.extras.data.is_empty() {
            put_box(out, kind::UDTA, |out| {
                put_all(out, &track.extras.data);
                if let Some(name) = &track.name {
                    put_box(out, kind::NAME, |out| out.extend_from_slice(name.as_bytes()));
                }
            });
        }
    }

    /// Writes the references to the tracks that the file still has.
    fn put_references(&self, out: &mut Vec<u8>, track: &Track) {
        let references = track.references.iter().map(|(kind, ids)| {
            let exists = |id: &u32| self.tracks.iter().any(|track| track.track.id == *id);
            (*kind, ids.iter().copied().filter(exists).collect::<Vec<_>>())
        });
        let references: Vec<_> = references.filter(|(_, ids)| !ids.is_empty()).collect();
        if !references.is_empty() {
            put_box(out, kind::TREF, |out| {
                for (kind, ids) in references {
                    put_box(out, kind, |out| ids.iter().for_each(|id| put_u32(out, *id)));
                }
            });
        }
    }
}

impl MovieInfo {
    /// Returns whether some boxes have the form of QuickTime. Old files do not tell what they are.
    pub(super) fn is_quicktime(&self) -> bool {
        self.major_brand.map_or(true, |brand| brand == QUICKTIME)
    }
}

fn put_all(out: &mut Vec<u8>, boxes: &[Vec<u8>]) {
    boxes.iter().for_each(|bytes| out.extend_from_slice(bytes));
}

fn put_edits(out: &mut Vec<u8>, edits: &[Edit]) {
    const NOTHING: u64 = u64::MAX;

    let is_small =
        |edit: &Edit| u32::try_from(edit.duration).is_ok() && i32::try_from(edit.media_time.unwrap_or(0)).is_ok();
    let version = u8::from(!edits.iter().all(is_small));
    put_full_box(out, kind::ELST, version, 0, |out| {
        put_u32(out, to_u32(edits.len()));
        for edit in edits {
            put_time(out, version, edit.duration);
            match edit.media_time {
                None if version == 0 => put_u32(out, u32::MAX),
                time => put_time(out, version, time.unwrap_or(NOTHING)),
            }
            put_u32(out, edit.rate);
        }
    });
}

fn put_media_header(out: &mut Vec<u8>, track: &Track, duration: u64, is_quicktime: bool) {
    /// This is not a language: QuickTime files do not have `und`.
    const UNSPECIFIED_LANGUAGE: u16 = 0x7FFF;

    let date = encode_date(track.created);
    let version = time_version(duration.max(date));
    put_full_box(out, kind::MDHD, version, 0, |out| {
        put_dates(out, version, date);
        put_u32(out, track.timescale);
        put_time(out, version, duration);
        let language = track
            .language
            .as_deref()
            .and_then(language_code)
            .and_then(pack_language);
        put_u16(
            out,
            language.unwrap_or(if is_quicktime {
                UNSPECIFIED_LANGUAGE
            } else {
                UNDETERMINED_LANGUAGE
            }),
        );
        put_u16(out, 0);
    });
}

fn put_handler(out: &mut Vec<u8>, track: &Track, is_quicktime: bool) {
    put_full_box(out, kind::HDLR, 0, 0, |out| {
        out.extend_from_slice(if is_quicktime { b"mhlr" } else { &[0; 4] });
        out.extend_from_slice(&track.handler);
        out.extend_from_slice(&[0; 12]);
        let name = track.handler_name.as_bytes();
        if is_quicktime {
            let name = &name[..name.len().min(255)];
            out.push(u8::try_from(name.len()).unwrap_or(0));
            out.extend_from_slice(name);
        } else {
            out.extend_from_slice(name);
            out.push(0);
        }
    });
}

/// Writes what comes before the tables: the header for the type of the track, which copies already have.
fn put_information_header(out: &mut Vec<u8>, track: &Track) {
    let is_header = |bytes: &Vec<u8>| bytes.get(6..8) == Some(b"hd") && bytes.get(4..8) != Some(b"mdhd");
    if !track.extras.information.iter().any(is_header) {
        match (track.kind, &track.handler) {
            (MediaKind::Video, _) => put_full_box(out, kind::VMHD, 0, 1, |out| out.extend_from_slice(&[0; 8])),
            (MediaKind::Audio, _) => put_full_box(out, kind::SMHD, 0, 0, |out| out.extend_from_slice(&[0; 4])),
            (_, b"subt") => put_full_box(out, *b"sthd", 0, 0, |_| {}),
            _ => put_full_box(out, kind::NMHD, 0, 0, |_| {}),
        }
    }
    put_all(out, &track.extras.information);
}

impl OutputTrack<'_> {
    /// Returns how long the track is played, in units of the movie.
    pub(super) fn duration(&self, timescale: u32) -> u64 {
        if self.edits.is_empty() {
            return rescale(self.index.presentation_end(), self.track.timescale, timescale);
        }
        let edits = self.edits.iter();
        edits.fold(0, |sum, edit| sum.saturating_add(edit.duration))
    }

    /// Writes the content of an `stbl`. `out` starts at `position` in the file.
    fn put_tables(&self, out: &mut Vec<u8>, position: u64) {
        /// Position of the number of the file that has the samples.
        const REFERENCE: std::ops::Range<usize> = 14..16;

        let index = self.index;
        put_full_box(out, kind::STSD, self.track.extras.entries_version, 0, |out| {
            put_u32(out, to_u32(self.entries.len()));
            for entry in self.entries.iter() {
                let start = out.len();
                out.extend_from_slice(entry.as_bytes());
                if let Some(reference) = out[start..].get_mut(REFERENCE) {
                    reference.copy_from_slice(&[0, 1]);
                }
            }
        });
        let runs: Vec<_> = match self.grouping {
            // Each instant has its own sample.
            Some(_) if index.is_empty() => Vec::new(),
            Some(_) => vec![(u32::try_from(index.duration()).unwrap_or(u32::MAX), 1)],
            None => index.runs().iter().map(|run| (run.count, run.duration)).collect(),
        };
        let sample_count = self
            .grouping
            .map_or(index.len(), |_| runs.first().map_or(0, |run| run.0));
        put_runs(out, kind::STTS, 0, runs.iter().copied());
        if let Some(keyframes) = index.keyframes() {
            put_full_box(out, kind::STSS, 0, 0, |out| {
                put_u32(out, to_u32(keyframes.len()));
                keyframes.iter().for_each(|number| put_u32(out, *number));
            });
        }
        if !index.offsets().is_empty() {
            let version = u8::from(index.lowest_offset() < 0);
            let offsets = index.offsets().iter();
            let offsets = offsets.map(|run| (run.count, u32::from_be_bytes(run.offset.to_be_bytes())));
            put_runs(out, kind::CTTS, version, offsets);
        }
        if !index.dependencies().is_empty() {
            put_full_box(out, kind::SDTP, 0, 0, |out| out.extend_from_slice(index.dependencies()));
        }
        let samples_in = |chunk: &Chunk| match self.grouping {
            Some(grouping) => grouping.samples_in(chunk.len),
            None => chunk.sample_count,
        };
        put_chunk_runs(
            out,
            self.chunks.iter().map(|chunk| (samples_in(chunk), chunk.description)),
        );
        put_full_box(out, kind::STSZ, 0, 0, |out| {
            let first = index.sizes().first().copied().unwrap_or(0);
            // For a sound without compression, a single size means that each packet is an instant, whatever this size is.
            let is_pcm = self.track.entries.iter().any(|entry| entry.sound_unit().is_some());
            let same = match self.grouping {
                Some(Grouping {
                    unit_len,
                    unit_samples: 1,
                }) => unit_len,
                // This is what QuickTime writes when several samples are in the same bytes.
                Some(_) => 1,
                None if !is_pcm && index.sizes().iter().all(|size| *size == first) => first,
                None => 0,
            };
            put_u32(out, same);
            put_u32(out, sample_count);
            if same == 0 {
                index.sizes().iter().for_each(|size| put_u32(out, *size));
            }
        });
        put_chunk_offsets(out, self.chunks);
        for GroupDescriptions { kind, entries } in &self.group_descriptions {
            put_group_descriptions(out, *kind, entries);
        }
        self.groups.iter().for_each(|groups| put_groups(out, groups));
        if !self.auxiliary.is_empty() {
            let mut cursor = SampleCursor::default();
            let samples = (0..index.len()).map_while(|number| {
                let sample = cursor.next(index)?;
                self.auxiliary.get(number, &sample)
            });
            put_auxiliary(out, position, &samples.collect::<Vec<_>>());
        }
    }
}

/// Writes what the encryption of some samples needs. `out` starts at `position` in the file, or in what the positions are relative to.
///
/// The sizes and the position of this data are in other boxes, for the readers that do not know the first one.
fn put_auxiliary(out: &mut Vec<u8>, position: u64, samples: &[SampleProtection<'_>]) {
    let has_parts = samples.iter().any(|sample| sample.entry.len() > sample.iv_len);
    let mut lens = Vec::with_capacity(samples.len());
    let mut start = 0;
    put_full_box(out, kind::SENC, 0, if has_parts { HAS_SUBSAMPLES } else { 0 }, |out| {
        put_u32(out, to_u32(samples.len()));
        start = position + out.len() as u64;
        for sample in samples {
            let before = out.len();
            out.extend_from_slice(sample.entry);
            if has_parts && sample.entry.len() <= sample.iv_len {
                // All of them need a number of parts.
                put_u16(out, u16::from(sample.whole_len > 0));
                if sample.whole_len > 0 {
                    put_u16(out, 0);
                    put_u32(out, sample.whole_len);
                }
            }
            lens.push(out.len() - before);
        }
    });
    // A packet with more than about 40 parts cannot be described there.
    let lens: Option<Vec<u8>> = lens.into_iter().map(|len| u8::try_from(len).ok()).collect();
    let Some(lens) = lens else {
        return;
    };
    let same = lens
        .first()
        .copied()
        .filter(|first| lens.iter().all(|len| len == first));
    put_full_box(out, kind::SAIZ, 0, 0, |out| {
        out.push(same.unwrap_or(0));
        put_u32(out, to_u32(lens.len()));
        if same.unwrap_or(0) == 0 {
            out.extend_from_slice(&lens);
        }
    });
    put_full_box(out, kind::SAIO, 1, 0, |out| {
        put_u32(out, 1);
        put_u64(out, start);
    });
}

/// Writes a table of numbers of samples and their value.
fn put_runs(out: &mut Vec<u8>, kind: FourCc, version: u8, runs: impl ExactSizeIterator<Item = (u32, u32)>) {
    put_full_box(out, kind, version, 0, |out| {
        put_u32(out, to_u32(runs.len()));
        for (count, value) in runs {
            put_u32(out, count);
            put_u32(out, value);
        }
    });
}

fn put_group_descriptions(out: &mut Vec<u8>, kind: FourCc, entries: &[Vec<u8>]) {
    let first_len = entries.first().map_or(0, Vec::len);
    let same_len = entries.iter().all(|entry| entry.len() == first_len);
    put_full_box(out, kind::SGPD, 1, 0, |out| {
        out.extend_from_slice(&kind);
        put_u32(out, if same_len { to_u32(first_len) } else { 0 });
        put_u32(out, to_u32(entries.len()));
        for entry in entries {
            if !same_len || first_len == 0 {
                put_u32(out, to_u32(entry.len()));
            }
            out.extend_from_slice(entry);
        }
    });
}

fn put_groups(out: &mut Vec<u8>, groups: &GroupRuns) {
    put_full_box(out, kind::SBGP, u8::from(groups.parameter.is_some()), 0, |out| {
        out.extend_from_slice(&groups.kind);
        groups
            .parameter
            .into_iter()
            .for_each(|parameter| put_u32(out, parameter));
        put_u32(out, to_u32(groups.runs.len()));
        for run in &groups.runs {
            put_u32(out, run.count);
            put_u32(out, run.description);
        }
    });
}

/// Encodes a `moof` and the header of the `mdat` that follows it, where the data of the parts comes in the same order.
///
/// Returns `None` if they are too large for the fields.
pub(super) fn encode_fragment(sequence_number: u32, parts: &[FragmentPart<'_>]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut offset_fields = Vec::new();
    put_box(&mut bytes, kind::MOOF, |out| {
        put_full_box(out, kind::MFHD, 0, 0, |out| put_u32(out, sequence_number));
        for part in parts {
            put_box(out, kind::TRAF, |out| offset_fields.push(part.put(out)));
        }
    });
    let mut data_len = 0u64;
    for (part, field) in parts.iter().zip(offset_fields) {
        let offset = i32::try_from((bytes.len() + BOX_HEADER_LEN) as u64 + data_len).ok()?;
        bytes[field..field + 4].copy_from_slice(&offset.to_be_bytes());
        data_len += part.samples.iter().map(|sample| u64::from(sample.len)).sum::<u64>();
    }
    let size = u32::try_from(data_len + BOX_HEADER_LEN as u64).ok()?;
    put_u32(&mut bytes, size);
    bytes.extend_from_slice(&kind::MDAT);
    Some(bytes)
}

/// Returns the flags of a sample, which have the byte of an `sdtp` box.
fn sample_flags(sample: &NewSample) -> u32 {
    const IS_NOT_KEYFRAME: u32 = 0x1_0000;
    match (sample.dependencies, sample.is_keyframe) {
        (0, true) => KEY_SAMPLE_FLAGS,
        (0, false) => DELTA_SAMPLE_FLAGS,
        (dependencies, is_keyframe) => {
            let flags = u32::from(dependencies) << 20;
            if is_keyframe {
                flags
            } else {
                flags | IS_NOT_KEYFRAME
            }
        }
    }
}

impl FragmentPart<'_> {
    /// Writes the content of a `traf`. Returns where the position of the data must be written.
    fn put(&self, out: &mut Vec<u8>) -> usize {
        const HAS_DESCRIPTION: u32 = 0x2;
        const HAS_DURATION: u32 = 0x8;
        const HAS_LEN: u32 = 0x10;
        const HAS_FLAGS: u32 = 0x20;
        const STARTS_AT_FRAGMENT: u32 = 0x2_0000;

        const HAS_DATA_OFFSET: u32 = 0x1;
        const HAS_FIRST_FLAGS: u32 = 0x4;
        const HAS_DURATIONS: u32 = 0x100;
        const HAS_LENS: u32 = 0x200;
        const HAS_SAMPLE_FLAGS: u32 = 0x400;
        const HAS_OFFSETS: u32 = 0x800;

        let first = self.samples.first().copied().unwrap_or_default();
        // The flags of all the samples but the first one, if they are the same.
        let usual_flags = sample_flags(self.samples.get(1).unwrap_or(&first));
        let (mut duration, mut len) = (first.duration, first.len);
        let mut fields = HAS_DATA_OFFSET;
        let mut count = to_u32(self.samples.len());
        if let Some(Grouping { unit_len, unit_samples }) = self.grouping {
            let total: u64 = self.samples.iter().map(|sample| u64::from(sample.len)).sum();
            count = u32::try_from(total / u64::from(unit_len.max(1))).unwrap_or(u32::MAX);
            (duration, len) = (unit_samples, unit_len);
        } else {
            let mut set = |flag, is_set: &dyn Fn(&NewSample) -> bool| {
                fields |= if self.samples.iter().any(is_set) { flag } else { 0 };
            };
            set(HAS_DURATIONS, &|sample| sample.duration != duration);
            set(HAS_LENS, &|sample| sample.len != len);
            set(HAS_OFFSETS, &|sample| sample.composition_offset != 0);
        }
        if self
            .samples
            .iter()
            .skip(1)
            .any(|sample| sample_flags(sample) != usual_flags)
        {
            fields |= HAS_SAMPLE_FLAGS;
        } else if sample_flags(&first) != usual_flags {
            fields |= HAS_FIRST_FLAGS;
        }

        put_full_box(
            out,
            kind::TFHD,
            0,
            STARTS_AT_FRAGMENT | HAS_DESCRIPTION | HAS_DURATION | HAS_LEN | HAS_FLAGS,
            |out| {
                put_u32(out, self.track_id);
                put_u32(out, self.entry + 1);
                put_u32(out, duration);
                put_u32(out, len);
                put_u32(out, usual_flags);
            },
        );
        put_full_box(out, kind::TFDT, 1, 0, |out| put_u64(out, self.start));
        let lowest_offset = self.samples.iter().map(|sample| sample.composition_offset).min();
        let version = u8::from(lowest_offset.is_some_and(|offset| offset < 0));
        let mut offset_field = 0;
        put_full_box(out, kind::TRUN, version, fields, |out| {
            put_u32(out, count);
            offset_field = out.len();
            put_u32(out, 0);
            if fields & HAS_FIRST_FLAGS != 0 {
                put_u32(out, sample_flags(&first));
            }
            if fields & (HAS_DURATIONS | HAS_LENS | HAS_SAMPLE_FLAGS | HAS_OFFSETS) == 0 {
                return;
            }
            for sample in &self.samples {
                if fields & HAS_DURATIONS != 0 {
                    put_u32(out, sample.duration);
                }
                if fields & HAS_LENS != 0 {
                    put_u32(out, sample.len);
                }
                if fields & HAS_SAMPLE_FLAGS != 0 {
                    put_u32(out, sample_flags(sample));
                }
                if fields & HAS_OFFSETS != 0 {
                    out.extend_from_slice(&sample.composition_offset.to_be_bytes());
                }
            }
        });
        self.groups.iter().for_each(|groups| put_groups(out, groups));
        if !self.auxiliary.is_empty() {
            // The fragment starts at the beginning of `out`.
            put_auxiliary(out, 0, &self.auxiliary);
        }
        offset_field
    }
}
