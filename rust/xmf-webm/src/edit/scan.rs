//! Finds the clusters of a file that may be damaged.
//!
//! The sizes of the clusters are not trusted: each one is read block by block, up to something that cannot be there. The search
//! then goes on at the next cluster that makes sense.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek};

use super::repair::{Problem, ProblemKind};
use super::sorter::WINDOW_NS;
use crate::ebml::{id, other_id};
use crate::parse::{read_block, read_block_group, Element, ParseError, Result, Source};

/// How much earlier than another one a picture that needs it can be. Slow videos can have a picture per second.
const REORDERED_WINDOW_NS: u64 = 10 * WINDOW_NS;

/// How many bytes to search at once.
const SEARCH_LEN: usize = 64 * 1024;

/// How many elements can come before the first block of a cluster. There are usually one or two.
const MAX_LEADING_ELEMENTS: usize = 8;

/// Largest element of a cluster that is neither a block nor padding.
const MAX_SMALL_LEN: u64 = 8;

/// Where to look for clusters, and what the header tells about them.
#[derive(Debug, Clone)]
pub(super) struct Layout {
    pub(super) start: u64,
    /// End of the segment, when the header tells it.
    pub(super) stop: Option<u64>,
    pub(super) timecode_scale_ns: u64,
    /// Numbers of the tracks, or nothing if they are not known.
    pub(super) tracks: Option<Vec<u64>>,
    /// Numbers of the videos whose pictures can come after later ones.
    pub(super) reordered_tracks: Vec<u64>,
}

/// What was found in a file, without the data of its frames.
#[derive(Debug, Default)]
pub(super) struct Scan {
    pub(super) clusters: Vec<ScannedCluster>,
    pub(super) problems: Vec<Problem>,
    /// Positions of the tags and chapters after the first cluster.
    pub(super) metadata: Vec<u64>,
    /// Position of the first cues after the first cluster.
    pub(super) cues: Option<u64>,
    /// Whether the end of the recording is there.
    pub(super) has_end: bool,
    /// Positions of the frames whose time is wrong.
    pub(super) wrong_times: BTreeSet<u64>,
}

/// Cluster that can be read, at least in part.
#[derive(Debug, Clone)]
pub(super) struct ScannedCluster {
    pub(super) start: u64,
    /// Position of its first child.
    pub(super) payload: u64,
    /// Position after its timecode.
    pub(super) blocks: u64,
    pub(super) timecode: u64,
    /// Where to stop reading: its end, or the first block that can be damaged.
    pub(super) stop: u64,
    /// Timecodes of its blocks.
    pub(super) first: i64,
    pub(super) last: i64,
    /// Whether something is lost after it.
    pub(super) is_damaged: bool,
    /// Whether its timecode was wrong, and is a guess now.
    pub(super) has_wrong_time: bool,
}

/// What is at a position.
#[derive(Debug)]
enum Found {
    Cluster {
        /// End that its size tells.
        stop: Option<u64>,
    },
    Timecode(u64),
    Block {
        track: u64,
        timecode: i64,
        /// Position of the first frame.
        frame: u64,
    },
    Metadata,
    Cues,
    /// Something else that can be between clusters.
    TopLevel,
    Other,
    AnotherRecording,
    /// The element goes over the end of the file.
    Cut,
    Damage,
}

/// Cluster that is being read.
#[derive(Debug)]
struct OpenCluster {
    start: u64,
    payload: u64,
    /// End that its size tells.
    declared_stop: Option<u64>,
    is_stop_right: bool,
    /// Its timecode, and the position after it.
    timecode: Option<(u64, u64)>,
    /// Smallest timecode of its blocks.
    first: Option<i64>,
    /// Position and timecode of the last element, if it is a block.
    last_block: Option<(u64, i64)>,
    tracks: BTreeMap<u64, TrackTimes>,
}

/// Last times of a track, to find one that is alone in being wrong.
#[derive(Debug, Clone, Copy)]
struct TrackTimes {
    /// Largest one, without the last.
    max: Option<i64>,
    last: i64,
    last_frame: u64,
}

impl Layout {
    /// Returns a time in nanoseconds.
    pub(super) fn to_ns(&self, timecode: i64) -> u64 {
        u64::try_from(timecode)
            .unwrap_or(0)
            .saturating_mul(self.timecode_scale_ns)
            .min(i64::MAX as u64)
    }

    /// Largest difference between times of a track that are in order for the output.
    fn window(&self, track: u64) -> i64 {
        self.to_window(self.reordered_tracks.contains(&track))
    }

    /// Same as [`window`](Self::window), for clusters.
    pub(super) fn cluster_window(&self) -> i64 {
        self.to_window(!self.reordered_tracks.is_empty())
    }

    fn to_window(&self, is_reordered: bool) -> i64 {
        let window_ns = if is_reordered { REORDERED_WINDOW_NS } else { WINDOW_NS };
        i64::try_from(window_ns / self.timecode_scale_ns.max(1)).unwrap_or(i64::MAX)
    }
}

impl ScannedCluster {
    /// Returns its timecode, for comparisons.
    pub(super) fn time(&self) -> i64 {
        i64::try_from(self.timecode).unwrap_or(i64::MAX)
    }
}

/// Reads the headers of all the blocks.
///
/// # Errors
///
/// Fails when the input fails.
pub(super) fn scan<R: Read + Seek>(source: &mut Source<R>, layout: &Layout) -> Result<Scan> {
    let mut scan = Scan::default();
    let mut cluster: Option<OpenCluster> = None;
    let mut position = layout.start;
    // What is lost since the last cluster.
    let mut loss: Option<Problem> = None;
    while position < source.len() {
        let timecode = cluster
            .as_ref()
            .map(|cluster| cluster.timecode.map(|(timecode, _)| timecode));
        let (found, end) = find(source, position, timecode, layout.tracks.as_deref())?;
        if matches!(found, Found::Damage | Found::Cut) {
            let is_after_end = layout.stop == Some(position);
            // The last block is before the damage. It can contain a part of it, or have a wrong size and thus the start of
            // the next cluster.
            let last_block = cluster
                .as_ref()
                .filter(|cluster| cluster.declared_stop != Some(position));
            let last_block = last_block
                .and_then(|cluster| cluster.last_block)
                .filter(|_| !is_after_end);
            let from = last_block.map_or(position, |(start, _)| start + 1);
            let next = search(source, from, layout.tracks.as_deref())?;

            let is_cut = matches!(found, Found::Cut);
            let time = scan.last_time(cluster.as_ref());
            let end = next.unwrap_or(source.len());
            if next.is_none() && (is_after_end || is_cut) {
                forgive_missing_end(&mut cluster, source.len());
                let kind = if is_after_end {
                    ProblemKind::ExtraBytes
                } else {
                    ProblemKind::Truncated
                };
                scan.close(cluster.take(), position, false, layout);
                scan.has_end |= is_after_end;
                scan.problems
                    .push(Problem::new(kind, position, end - position, layout.to_ns(time)));
                return Ok(scan);
            }
            let (start, time) = last_block.unwrap_or((position, time));
            scan.close(cluster.take(), start, true, layout);
            loss = Some(Problem::new(
                ProblemKind::DamagedData,
                start,
                end - start,
                layout.to_ns(time),
            ));
            if next.is_none() {
                break;
            }
            position = end;
            continue;
        }

        let is_top_level = matches!(
            found,
            Found::Cluster { .. } | Found::Metadata | Found::Cues | Found::TopLevel | Found::AnotherRecording
        );
        if is_top_level {
            scan.close(cluster.take(), position, false, layout);
        }
        match found {
            Found::Cluster { stop } => {
                cluster = Some(OpenCluster {
                    start: position,
                    payload: end,
                    declared_stop: stop,
                    is_stop_right: false,
                    timecode: None,
                    first: None,
                    last_block: None,
                    tracks: BTreeMap::new(),
                });
            }
            Found::AnotherRecording => {
                let time = layout.to_ns(scan.last_time(None));
                let len = source.len() - position;
                scan.problems.extend(loss.take());
                scan.problems
                    .push(Problem::new(ProblemKind::AnotherRecording, position, len, time));
                scan.has_end = true;
                return Ok(scan);
            }
            Found::Metadata => scan.metadata.push(position),
            // There can be more in another recording.
            Found::Cues => scan.cues = scan.cues.or(Some(position)),
            _ => {}
        }
        if let Some(cluster) = &mut cluster {
            cluster.last_block = None;
            match found {
                Found::Timecode(timecode) => cluster.timecode = Some((timecode, end)),
                Found::Block { track, timecode, frame } => {
                    if let Some(loss) = loss.take() {
                        scan.problems.push(loss.until(layout.to_ns(timecode)));
                    }
                    cluster.first = Some(cluster.first.map_or(timecode, |first| first.min(timecode)));
                    cluster.last_block = Some((position, timecode));
                    scan.wrong_times
                        .extend(cluster.wrong_time(track, timecode, frame, layout.window(track)));
                }
                _ => {}
            }
            cluster.is_stop_right |= cluster.declared_stop == Some(end);
        }
        position = end;
    }
    scan.has_end = loss.is_none() && layout.stop.is_some();
    forgive_missing_end(&mut cluster, source.len());
    scan.problems.extend(loss);
    scan.close(cluster, position, false, layout);
    Ok(scan)
}

/// Does not call the size of a cluster wrong when the file stops before its end.
fn forgive_missing_end(cluster: &mut Option<OpenCluster>, file_len: u64) {
    if let Some(cluster) = cluster {
        cluster.is_stop_right |= cluster.declared_stop > Some(file_len);
    }
}

impl Scan {
    fn last_time(&self, cluster: Option<&OpenCluster>) -> i64 {
        let last = self.clusters.last().map(|cluster| cluster.last);
        cluster.and_then(OpenCluster::last_time).or(last).unwrap_or(0)
    }

    fn close(&mut self, cluster: Option<OpenCluster>, stop: u64, is_damaged: bool, layout: &Layout) {
        let Some(cluster) = cluster else { return };
        let (Some((timecode, blocks)), Some(first)) = (cluster.timecode, cluster.first) else {
            self.lose_after_last(is_damaged);
            return;
        };
        let last = cluster.last_time().unwrap_or(first);
        // Its size is wrong, or the file stops exactly between two blocks.
        if !is_damaged && !cluster.is_stop_right && cluster.declared_stop.is_some() {
            let problem = Problem::new(ProblemKind::DamagedData, cluster.start, 0, layout.to_ns(first));
            self.problems.push(problem);
        }
        // Nothing may be left, when only its first block is there.
        if stop > blocks {
            self.clusters.push(ScannedCluster {
                start: cluster.start,
                payload: cluster.payload,
                blocks,
                timecode,
                stop,
                first,
                last,
                is_damaged,
                has_wrong_time: false,
            });
        } else {
            self.lose_after_last(is_damaged);
        }
    }

    /// Remembers that a cluster is lost.
    fn lose_after_last(&mut self, is_lost: bool) {
        if let Some(cluster) = self.clusters.last_mut() {
            cluster.is_damaged |= is_lost;
        }
    }
}

impl OpenCluster {
    /// Returns the largest timecode of its blocks, without those that are wrong.
    fn last_time(&self) -> Option<i64> {
        // A picture can come after later ones.
        self.tracks
            .values()
            .map(|times| times.max.max(Some(times.last)))
            .max()?
    }

    /// Returns the position of a frame whose time is wrong, now that the next one of its track is known.
    fn wrong_time(&mut self, track: u64, timecode: i64, frame: u64, window: i64) -> Option<u64> {
        let Some(times) = self.tracks.get_mut(&track) else {
            let times = TrackTimes {
                max: None,
                last: timecode,
                last_frame: frame,
            };
            self.tracks.insert(track, times);
            return None;
        };
        let TrackTimes { max, last, last_frame } = *times;
        if timecode.saturating_add(window) >= last {
            *times = TrackTimes {
                max: max.max(Some(last)),
                last: timecode,
                last_frame: frame,
            };
            return None;
        }
        // It is the last one if this one follows those before.
        if max.map_or(true, |max| timecode.saturating_add(window) >= max) {
            times.last = timecode;
            times.last_frame = frame;
            return Some(last_frame);
        }
        Some(frame)
    }
}

/// Tells what is at `position`, and where it ends.
///
/// `cluster` is absent out of a cluster, and has the timecode of the cluster once it is known.
fn find<R: Read + Seek>(
    source: &mut Source<R>,
    position: u64,
    cluster: Option<Option<u64>>,
    tracks: Option<&[u64]>,
) -> Result<(Found, u64)> {
    match try_find(source, position, cluster, tracks) {
        Err(ParseError::Truncated { .. }) => Ok((Found::Cut, position)),
        Err(error @ ParseError::Io(_)) => Err(error),
        Err(_) => Ok((Found::Damage, position)),
        found => found,
    }
}

fn try_find<R: Read + Seek>(
    source: &mut Source<R>,
    position: u64,
    cluster: Option<Option<u64>>,
    tracks: Option<&[u64]>,
) -> Result<(Found, u64)> {
    const DAMAGE: (Found, u64) = (Found::Damage, 0);

    let (id, size_offset) = source.read_id(position, None)?;
    let is_known = match id {
        id::EBML | id::CLUSTER | id::VOID | other_id::CRC_32 => true,
        id::CUES | id::TAGS | id::CHAPTERS | id::ATTACHMENTS | id::SEEK_HEAD | id::INFO | id::TRACKS => true,
        id::TIMECODE => cluster == Some(None),
        id::SIMPLE_BLOCK | id::BLOCK_GROUP => matches!(cluster, Some(Some(_))),
        id::PREV_SIZE | other_id::POSITION | other_id::SILENT_TRACKS | other_id::ENCRYPTED_BLOCK => cluster.is_some(),
        _ => false,
    };
    if !is_known {
        return Ok(DAMAGE);
    }
    let size = source.read_size(size_offset, None)?;
    if id == id::CLUSTER {
        let stop = (!size.is_unknown).then_some(size.payload + size.value);
        return Ok((Found::Cluster { stop }, size.payload));
    }
    let end = size.payload + size.value;
    let is_small = matches!(id, id::TIMECODE | id::PREV_SIZE | other_id::POSITION | other_id::CRC_32);
    if size.is_unknown || (is_small && !(1..=MAX_SMALL_LEN).contains(&size.value)) {
        return Ok(DAMAGE);
    }
    if end > source.len() {
        return Ok((Found::Cut, position));
    }
    let element = Element {
        id,
        start: size.payload,
        end,
    };
    let found = match id {
        id::EBML => {
            let (id, _) = source.read_id(end, None)?;
            if id == id::SEGMENT {
                Found::AnotherRecording
            } else {
                Found::Damage
            }
        }
        id::TIMECODE => Found::Timecode(source.uint(element)?),
        // They can be empty.
        id::SIMPLE_BLOCK | id::BLOCK_GROUP if element.len() == 0 => Found::Other,
        id::SIMPLE_BLOCK | id::BLOCK_GROUP => {
            let timecode = cluster.flatten().unwrap_or(0);
            let block = if id == id::SIMPLE_BLOCK {
                read_block(source, element, timecode)?
            } else {
                read_block_group(source, element, timecode)?
            };
            if tracks.is_some_and(|tracks| !tracks.contains(&block.track)) {
                return Ok(DAMAGE);
            }
            Found::Block {
                track: block.track,
                timecode: block.timecode,
                frame: block.frames.first().map_or(position, |frame| frame.offset),
            }
        }
        id::TAGS | id::CHAPTERS => Found::Metadata,
        id::CUES => Found::Cues,
        id::ATTACHMENTS | id::SEEK_HEAD | id::INFO | id::TRACKS => Found::TopLevel,
        _ => Found::Other,
    };
    Ok((found, end))
}

/// Returns the position of the next cluster that makes sense, or of another recording, at or after `from`.
pub(super) fn search<R: Read + Seek>(
    source: &mut Source<R>,
    mut from: u64,
    tracks: Option<&[u64]>,
) -> Result<Option<u64>> {
    const ID_LEN: usize = 4;
    let ids = [id::CLUSTER.to_be_bytes(), id::EBML.to_be_bytes()];
    let mut buffer = vec![0; SEARCH_LEN];
    loop {
        let left = usize::try_from(source.len().saturating_sub(from)).unwrap_or(usize::MAX);
        let bytes = &mut buffer[..left.min(SEARCH_LEN)];
        if bytes.len() < ID_LEN {
            return Ok(None);
        }
        source.read_at(from, bytes)?;
        for (index, start) in bytes.windows(ID_LEN).enumerate() {
            if ids.iter().any(|id| start == id) {
                let position = from + index as u64;
                if makes_sense(source, position, tracks)? {
                    return Ok(Some(position));
                }
            }
        }
        // An ID can be between two parts.
        from += (bytes.len() - ID_LEN + 1) as u64;
    }
}

/// Returns whether there is another recording at `position`, or a cluster whose first block is right.
fn makes_sense<R: Read + Seek>(source: &mut Source<R>, position: u64, tracks: Option<&[u64]>) -> Result<bool> {
    let (found, mut position) = find(source, position, None, tracks)?;
    match found {
        Found::Cluster { .. } => {}
        found => return Ok(matches!(found, Found::AnotherRecording)),
    }
    let mut timecode = None;
    for _ in 0..MAX_LEADING_ELEMENTS {
        let (found, end) = find(source, position, Some(timecode), tracks)?;
        match found {
            Found::Block { .. } => return Ok(true),
            Found::Timecode(value) => timecode = Some(value),
            Found::Other => {}
            _ => return Ok(false),
        }
        position = end;
    }
    Ok(false)
}

/// Returns whether the block at `position` has this timecode.
pub(super) fn is_block_at<R: Read + Seek>(
    source: &mut Source<R>,
    cluster: &ScannedCluster,
    position: u64,
    timecode: i64,
) -> Result<bool> {
    let (found, _) = find(source, position, Some(Some(cluster.timecode)), None)?;
    Ok(matches!(found, Found::Block { timecode: found, .. } if found == timecode))
}
