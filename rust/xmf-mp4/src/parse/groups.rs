//! Groups of samples: what some samples of a track have in common, such as how much sound to decode before them.

use std::io::{Read, Seek};

use super::source::{Element, Source};
use super::{ParseError, Result};
use crate::boxes::{kind, FourCc};

/// Descriptions that are only in a fragment have numbers above this one.
const LOCAL_START: u32 = 0x1_0000;

/// How many descriptions are compared with a new one, which is often the same as a previous one.
const MAX_COMPARED: usize = 8;

/// How many types of groups a track can have. The next ones are ignored: real files have a few.
const MAX_KINDS: usize = 64;

/// The groups of a track.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SampleGroups {
    pub(crate) descriptions: Vec<GroupDescriptions>,
    pub(crate) assignments: Vec<GroupRuns>,
}

/// The descriptions of a type of group. This crate does not need to know what they mean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupDescriptions {
    pub(crate) kind: FourCc,
    pub(crate) entries: Vec<Vec<u8>>,
}

/// The group of each sample, for a type of group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupRuns {
    pub(crate) kind: FourCc,
    pub(crate) parameter: Option<u32>,
    /// Numbers of samples, and of their description. This starts at 1, and zero is for no group.
    pub(crate) runs: Vec<GroupRun>,
    /// Number of samples up to the end of each run.
    ends: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupRun {
    pub(crate) count: u32,
    pub(crate) description: u32,
}

impl GroupRuns {
    const fn new(kind: FourCc, parameter: Option<u32>) -> Self {
        Self {
            kind,
            parameter,
            runs: Vec::new(),
            ends: Vec::new(),
        }
    }

    /// Returns the runs when all the samples have the first description.
    pub(crate) fn for_all(kind: FourCc, count: u32) -> Self {
        Self {
            kind,
            parameter: None,
            runs: vec![GroupRun { count, description: 1 }],
            ends: vec![count.into()],
        }
    }

    /// Returns the number of samples in the runs.
    fn count(&self) -> u64 {
        self.ends.last().copied().unwrap_or(0)
    }

    fn push(&mut self, count: u32, description: u32) {
        if count == 0 {
            return;
        }
        let end = self.count() + u64::from(count);
        if let (Some(run), Some(last_end)) = (self.runs.last_mut(), self.ends.last_mut()) {
            let sum = run.count.checked_add(count).filter(|_| run.description == description);
            if let Some(sum) = sum {
                run.count = sum;
                *last_end = end;
                return;
            }
        }
        self.runs.push(GroupRun { count, description });
        self.ends.push(end);
    }
}

impl SampleGroups {
    /// Reads the groups in a table, or in a fragment. `sample_count` is the number of samples before them.
    pub(super) fn read<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        parent: Element,
        sample_count: u32,
        is_fragment: bool,
    ) -> Result<()> {
        // The numbers of the descriptions that are only in this fragment, for each type.
        let mut local: Vec<(FourCc, Vec<u32>)> = Vec::new();
        source.for_each_child(parent.start, parent.end, |source, element| {
            if element.kind == kind::SGPD {
                let (kind, entries) = read_descriptions(source, element)?;
                let numbers = entries
                    .into_iter()
                    .map(|entry| self.add_description(kind, entry, is_fragment));
                let numbers = numbers.collect();
                if is_fragment && local.len() < MAX_KINDS && !local.iter().any(|(other, _)| *other == kind) {
                    local.push((kind, numbers));
                }
            }
            Ok(())
        })?;
        source.for_each_child(parent.start, parent.end, |source, element| {
            if element.kind != kind::SBGP {
                return Ok(());
            }
            let (kind, parameter, runs) = read_runs(source, element)?;
            let numbers = local.iter().find(|(other, _)| *other == kind);
            let Some(assignment) = self.assignment(kind, parameter, sample_count) else {
                return Ok(());
            };
            for [count, description] in runs {
                let description = match description.checked_sub(LOCAL_START + 1) {
                    Some(position) if is_fragment => numbers
                        .and_then(|(_, numbers)| numbers.get(usize::try_from(position).ok()?).copied())
                        .unwrap_or(0),
                    _ => description,
                };
                assignment.push(count, description);
            }
            Ok(())
        })
    }

    /// Adds a description, unless `can_exist` and a recent one is the same. Returns its number, or zero if there are too many types.
    fn add_description(&mut self, kind: FourCc, entry: Vec<u8>, can_exist: bool) -> u32 {
        let position = self.descriptions.iter().position(|group| group.kind == kind);
        if position.is_none() && self.descriptions.len() == MAX_KINDS {
            return 0;
        }
        let position = position.unwrap_or_else(|| {
            self.descriptions.push(GroupDescriptions {
                kind,
                entries: Vec::new(),
            });
            self.descriptions.len() - 1
        });
        let entries = &mut self.descriptions[position].entries;
        let first = entries.len().saturating_sub(MAX_COMPARED);
        let same = entries[first..].iter().position(|other| can_exist && *other == entry);
        let position = same.map_or(entries.len(), |same| first + same);
        if same.is_none() {
            entries.push(entry);
        }
        u32::try_from(position + 1).unwrap_or(u32::MAX)
    }

    /// Returns the runs of a type of group, which start after the given number of samples, or nothing if there are too many types.
    fn assignment(&mut self, kind: FourCc, parameter: Option<u32>, sample_count: u32) -> Option<&mut GroupRuns> {
        let mut assignments = self.assignments.iter();
        let position = assignments.position(|other| (other.kind, other.parameter) == (kind, parameter));
        if position.is_none() && self.assignments.len() == MAX_KINDS {
            return None;
        }
        let position = position.unwrap_or_else(|| {
            self.assignments.push(GroupRuns::new(kind, parameter));
            self.assignments.len() - 1
        });
        let assignment = &mut self.assignments[position];
        assignment.truncate(sample_count);
        let missing = u64::from(sample_count) - assignment.count();
        assignment.push(u32::try_from(missing).unwrap_or(0), 0);
        Some(assignment)
    }

    /// Returns the groups of the samples from the one at `start` on. This is quick when there are few of them.
    pub(super) fn last_runs(&self, kind: FourCc, start: u32) -> Vec<GroupRun> {
        let assignment = self.assignments.iter().find(|other| other.kind == kind);
        assignment.map_or_else(Vec::new, |assignment| assignment.slice(start, u32::MAX).runs)
    }

    /// Returns the groups of a part of the samples.
    pub(crate) fn cut(&self, start: u32, count: u32) -> Self {
        Self {
            descriptions: self.descriptions.clone(),
            assignments: self.slice(start, count),
        }
    }

    /// Adds the groups of the samples that come after the `sample_count` ones of this track.
    pub(crate) fn append(&mut self, next: &Self, sample_count: u32) {
        // The numbers of the descriptions, for each type.
        let mut numbers = Vec::with_capacity(next.descriptions.len());
        for GroupDescriptions { kind, entries } in &next.descriptions {
            let entries = entries.iter().cloned();
            let new: Vec<u32> = entries.map(|entry| self.add_description(*kind, entry, true)).collect();
            numbers.push((*kind, new));
        }
        for assignment in &next.assignments {
            let numbers = numbers.iter().find(|(kind, _)| *kind == assignment.kind);
            let Some(own) = self.assignment(assignment.kind, assignment.parameter, sample_count) else {
                continue;
            };
            for run in &assignment.runs {
                let position = run
                    .description
                    .checked_sub(1)
                    .and_then(|position| usize::try_from(position).ok());
                let number = position
                    .zip(numbers)
                    .and_then(|(position, (_, numbers))| numbers.get(position));
                own.push(run.count, number.copied().unwrap_or(0));
            }
        }
    }

    /// Returns the groups of some samples, whose descriptions keep their numbers.
    pub(crate) fn slice(&self, start: u32, count: u32) -> Vec<GroupRuns> {
        let slices = self.assignments.iter().map(|assignment| assignment.slice(start, count));
        let is_used = |runs: &GroupRuns| runs.runs.iter().any(|run| run.description != 0);
        slices.filter(is_used).collect()
    }
}

impl GroupRuns {
    fn truncate(&mut self, count: u32) {
        while let (Some(last), Some(end)) = (self.runs.last_mut(), self.ends.last_mut()) {
            let Some(excess) = end.checked_sub(count.into()).filter(|excess| *excess > 0) else {
                return;
            };
            match u32::try_from(excess) {
                Ok(excess) if excess < last.count => {
                    last.count -= excess;
                    *end = count.into();
                }
                _ => {
                    self.runs.pop();
                    self.ends.pop();
                }
            }
        }
    }

    /// Returns the runs of some samples. This does not look at the ones before, since each fragment of a file calls it.
    fn slice(&self, start: u32, count: u32) -> Self {
        let mut slice = Self::new(self.kind, self.parameter);
        let first = self.ends.partition_point(|end| *end <= u64::from(start));
        let (mut position, end) = (u64::from(start), u64::from(start) + u64::from(count));
        for (run, run_end) in self.runs[first..].iter().zip(&self.ends[first..]) {
            if position >= end {
                break;
            }
            let taken_end = end.min(*run_end);
            slice.push(u32::try_from(taken_end - position).unwrap_or(u32::MAX), run.description);
            position = taken_end;
        }
        slice
    }
}

/// Reads an `sgpd`.
fn read_descriptions<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<(FourCc, Vec<Vec<u8>>)> {
    let invalid = || ParseError::invalid(element.offset, "the groups of samples are invalid");
    let (version, _) = source.read_version(element)?;
    element.check_len(12)?;
    let kind = source.read_array(element.start + 4)?;
    let mut position = element.start + 8;
    let mut default_len = 0;
    if version >= 1 {
        default_len = source.read_u32(position)?;
        position += 4;
    }
    if version >= 2 {
        position += 4; // The group of the samples that have none.
    }
    if position + 4 > element.end {
        return Err(invalid());
    }
    let count = source.read_u32(position)?;
    position += 4;
    if version == 0 {
        // They have no length, but those that are in use all have the same one.
        let len = element.end - position;
        if count == 0 || len % u64::from(count) != 0 {
            return Err(invalid());
        }
        default_len = u32::try_from(len / u64::from(count)).map_err(|_| invalid())?;
        if default_len == 0 {
            return Err(invalid());
        }
    }
    // Larger numbers have another meaning.
    if count > LOCAL_START {
        return Err(invalid());
    }
    let mut entries = Vec::new();
    for _ in 0..count {
        let mut len = default_len;
        if len == 0 {
            if position + 4 > element.end {
                return Err(invalid());
            }
            len = source.read_u32(position)?;
            position += 4;
        }
        if u64::from(len) > element.end - position {
            return Err(invalid());
        }
        let mut entry = Vec::new();
        source.read_to(position, len.into(), &mut entry)?;
        entries.push(entry);
        position += u64::from(len);
    }
    Ok((kind, entries))
}

/// Type of the groups, its parameter, and pairs of a number of samples and of a description.
type Runs = (FourCc, Option<u32>, Vec<[u32; 2]>);

/// Reads an `sbgp`.
fn read_runs<R: Read + Seek>(source: &mut Source<R>, element: Element) -> Result<Runs> {
    let (version, _) = source.read_version(element)?;
    element.check_len(12)?;
    let kind = source.read_array(element.start + 4)?;
    let (parameter, count_offset) = match version {
        0 => (None, 8),
        _ => (Some(source.read_u32(element.start + 8)?), 12),
    };
    let runs = source.read_table::<2>(element, count_offset)?;
    Ok((kind, parameter, runs))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: FourCc = *b"abcd";

    /// Returns the description of each sample.
    fn all(runs: &GroupRuns) -> Vec<u32> {
        let samples = runs.runs.iter();
        let samples = samples.flat_map(|run| (0..run.count).map(|_| run.description));
        let samples: Vec<_> = samples.collect();
        assert_eq!(runs.count(), samples.len() as u64);
        assert_eq!(runs.runs.len(), runs.ends.len());
        assert!(runs.runs.iter().all(|run| run.count > 0));
        samples
    }

    #[test]
    fn parts_have_the_same_groups() {
        let mut runs = GroupRuns::new(KIND, None);
        for (count, description) in [(3, 1), (0, 9), (2, 1), (1, 0), (4, 2), (1, 1)] {
            runs.push(count, description);
        }
        let expected = all(&runs);
        assert_eq!((expected.len(), runs.runs.len()), (11, 4));
        for start in 0..13 {
            let first = expected.len().min(start);
            let start = u32::try_from(start).expect("small number");
            for count in 0..13 {
                let end = expected.len().min(first + count);
                let slice = runs.slice(start, u32::try_from(count).expect("small number"));
                assert_eq!(all(&slice), expected[first..end]);
            }
            assert_eq!(all(&runs.slice(start, u32::MAX)), expected[first..]);
            let mut shorter = runs.clone();
            shorter.truncate(start);
            assert_eq!(all(&shorter), expected[..first]);
        }
    }

    #[test]
    fn the_number_of_types_is_limited() {
        let mut groups = SampleGroups::default();
        for number in 0..1000u32 {
            let is_first = number < 64;
            assert_eq!(groups.assignment(KIND, Some(number), 0).is_some(), is_first);
            let description = groups.add_description(number.to_be_bytes(), vec![1], false);
            assert_eq!(description, u32::from(is_first));
        }
        // The known ones still work.
        assert!(groups
            .assignment(KIND, Some(3), 7)
            .is_some_and(|runs| runs.count() == 7));
        assert_eq!(groups.add_description(3u32.to_be_bytes(), vec![2], false), 2);
    }
}
