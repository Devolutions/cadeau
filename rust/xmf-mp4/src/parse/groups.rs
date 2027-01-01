//! Groups of samples: what some samples of a track have in common, such as how much sound to decode before them.

use std::io::{Read, Seek};

use super::source::{Element, Source};
use super::{ParseError, Result};
use crate::boxes::{kind, FourCc};

/// Descriptions that are only in a fragment have numbers above this one.
const LOCAL_START: u32 = 0x1_0000;

/// How many descriptions are compared with a new one, which is often the same as a previous one.
const MAX_COMPARED: usize = 8;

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
    /// Number of samples in the runs.
    count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupRun {
    pub(crate) count: u32,
    pub(crate) description: u32,
}

impl GroupRuns {
    /// Returns the runs when all the samples have the first description.
    pub(crate) fn for_all(kind: FourCc, count: u32) -> Self {
        Self {
            kind,
            parameter: None,
            runs: vec![GroupRun { count, description: 1 }],
            count: count.into(),
        }
    }

    fn push(&mut self, count: u32, description: u32) {
        self.count += u64::from(count);
        match self.runs.last_mut() {
            Some(run) if run.description == description && run.count.checked_add(count).is_some() => run.count += count,
            _ if count == 0 => {}
            _ => self.runs.push(GroupRun { count, description }),
        }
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
        // The numbers of the descriptions that are only in this fragment.
        let mut local: Vec<(FourCc, Vec<u32>)> = Vec::new();
        source.for_each_child(parent.start, parent.end, |source, element| {
            if element.kind == kind::SGPD {
                let (kind, entries) = read_descriptions(source, element)?;
                let numbers = entries
                    .into_iter()
                    .map(|entry| self.add_description(kind, entry, is_fragment));
                let numbers = numbers.collect();
                if is_fragment {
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
            let assignment = self.assignment(kind, parameter, sample_count);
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

    /// Adds a description, unless `can_exist` and a recent one is the same. Returns its number.
    fn add_description(&mut self, kind: FourCc, entry: Vec<u8>, can_exist: bool) -> u32 {
        let position = self.descriptions.iter().position(|group| group.kind == kind);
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

    /// Returns the runs of a type of group, which start after the given number of samples.
    fn assignment(&mut self, kind: FourCc, parameter: Option<u32>, sample_count: u32) -> &mut GroupRuns {
        let mut assignments = self.assignments.iter();
        let position = assignments.position(|other| (other.kind, other.parameter) == (kind, parameter));
        let position = position.unwrap_or_else(|| {
            self.assignments.push(GroupRuns {
                kind,
                parameter,
                runs: Vec::new(),
                count: 0,
            });
            self.assignments.len() - 1
        });
        let assignment = &mut self.assignments[position];
        assignment.truncate(sample_count);
        let missing = u64::from(sample_count) - assignment.count;
        assignment.push(u32::try_from(missing).unwrap_or(0), 0);
        assignment
    }

    /// Returns the groups of the samples from the one at `start` on. This is quick when there are few of them.
    pub(super) fn last_runs(&self, kind: FourCc, start: u32) -> Vec<GroupRun> {
        let Some(assignment) = self.assignments.iter().find(|other| other.kind == kind) else {
            return Vec::new();
        };
        let mut left = assignment.count.saturating_sub(start.into());
        let mut runs = Vec::new();
        for run in assignment.runs.iter().rev() {
            if left == 0 {
                break;
            }
            let count = run.count.min(u32::try_from(left).unwrap_or(u32::MAX));
            left -= u64::from(count);
            runs.push(GroupRun { count, ..*run });
        }
        runs.reverse();
        runs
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
            let own = self.assignment(assignment.kind, assignment.parameter, sample_count);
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
        while self.count > u64::from(count) {
            let Some(last) = self.runs.last_mut() else {
                return;
            };
            let excess = u32::try_from(self.count - u64::from(count)).unwrap_or(u32::MAX);
            let removed = excess.min(last.count);
            last.count -= removed;
            self.count -= u64::from(removed);
            if last.count == 0 {
                self.runs.pop();
            }
        }
    }

    fn slice(&self, start: u32, count: u32) -> Self {
        let mut slice = Self {
            kind: self.kind,
            parameter: self.parameter,
            runs: Vec::new(),
            count: 0,
        };
        let (mut to_skip, mut left) = (start, count);
        for run in &self.runs {
            let skipped = to_skip.min(run.count);
            to_skip -= skipped;
            let taken = left.min(run.count - skipped);
            left -= taken;
            slice.push(taken, run.description);
            if left == 0 {
                break;
            }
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
