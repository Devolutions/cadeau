//! Checks the signatures of a file.
//!
//! A program can play what this crate would not even see, for instance a frame at a position that only the index has. So this
//! accepts nothing but what the muxer of this crate writes.

use std::io::{Read, Seek};

use super::{hash_start, parse_text, BlockContent, Claim, Hash, SignatureVerifier, DURATION_NS, MAX_ALGORITHM_LEN};
use crate::ebml::{id, other_id};
use crate::event_list::{EventListCheck, EventListChecker};
use crate::order::can_reorder;
use crate::parse::{read_header, valid, AnySource, Block, Detail, Element, InputHeader, Result, Source};
use crate::reader::{Cursor, Step};
use crate::text::TextCue;

/// Longest text of a signature: 126 tracks, and a signature of 4096 bytes.
const MAX_TEXT_LEN: usize = 126 * 21 + 2 * 4096 + MAX_ALGORITHM_LEN + 128;

/// What the signatures of a file prove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SignatureCheck {
    /// Whether the file is as it was signed.
    pub result: SignatureResult,
    /// Nothing was changed, added or removed before this time. It is the end of the recording if the result is
    /// [`Complete`](SignatureResult::Complete), and 0 if nothing is proven.
    ///
    /// If the file was [changed](SignatureResult::Changed), this is only right for the frames that come before the change in the
    /// file.
    pub proven_ns: u64,
}

/// Whether a file is as it was signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureResult {
    /// The whole recording is as it was signed. Only the index and the list of the events can be missing.
    Complete,
    /// The file is right up to the last signature, but the end of the recording is missing: it was interrupted, is not finished,
    /// or someone removed the end. What comes after the last signature is not proven.
    EndMissing,
    /// There are no signatures.
    NotSigned,
    /// The file was changed or is damaged, or another key signed it.
    Changed,
}

/// Checks the signatures of a file, which are from a [muxer that signs](crate::Muxer::set_signer).
///
/// They tell who signed, that is, that someone had the private key. They do not tell when: the date in the file is only what the
/// signer wrote. An encrypted file is checked without its key.
///
/// The name of the program that wrote the file, its duration, the index and the sizes of the parts of the file are not signed, but
/// the index must lead to the right places. The [list of the events](crate::SegmentHeader::has_event_list) must have the events of
/// the file and nothing else, but it can be missing.
///
/// # Errors
///
/// Fails when the input fails, or when its start is not the one of a WebM file. What is damaged later is
/// [changed](SignatureResult::Changed).
pub fn check_signatures<R: Read + Seek>(input: R, verifier: &impl SignatureVerifier) -> Result<SignatureCheck> {
    check_source(Source::new(input)?.as_dyn(), verifier)
}

fn check_source(source: &mut AnySource<'_>, verifier: &impl SignatureVerifier) -> Result<SignatureCheck> {
    let input = read_header(source, Detail::All)?;
    let result = |result, proven_ns| Ok(SignatureCheck { result, proven_ns });
    let last = input.tracks.last().and_then(|track| track.description.as_ref());
    if !last.is_some_and(crate::Track::is_signatures) {
        return result(SignatureResult::NotSigned, 0);
    }
    let are_numbers_right = input
        .tracks
        .iter()
        .zip(1..)
        .all(|(track, number)| track.number == number);
    let track_count = input.tracks.len() - 1;
    if !are_numbers_right || track_count == 0 {
        return result(SignatureResult::Changed, 0);
    }
    let mut file = File {
        scale_ns: input.info.timecode_scale_ns,
        source,
        input,
        track_count,
    };
    let Some(start) = file.hash_start(verifier)? else {
        return result(SignatureResult::Changed, 0);
    };
    let Some(content) = file.survey()? else {
        return result(SignatureResult::Changed, 0);
    };
    if content.claims.is_empty() {
        let is_right = content.is_right;
        return result(
            if is_right {
                SignatureResult::NotSigned
            } else {
                SignatureResult::Changed
            },
            0,
        );
    }
    let count = file.verify(&content.claims, &start, verifier)?;
    let Some(last) = count.checked_sub(1).and_then(|last| content.claims.get(last)) else {
        return result(SignatureResult::Changed, 0);
    };
    let claim = &last.claim;
    let is_right = content.is_right && count == content.claims.len();
    if claim.is_end {
        let is_whole = is_right && claim.counts == content.counts;
        return result(
            if is_whole {
                SignatureResult::Complete
            } else {
                SignatureResult::Changed
            },
            claim.time_ns,
        );
    }
    // Someone can add a frame with an earlier time after the last signature.
    let proven_ns = file
        .first_unsigned_ns(&claim.counts)?
        .map_or(claim.time_ns, |time| time.min(claim.time_ns));
    result(
        if is_right {
            SignatureResult::EndMissing
        } else {
            SignatureResult::Changed
        },
        proven_ns,
    )
}

/// Claim that is not checked yet.
struct SignedClaim {
    claim: Claim,
    signature: Vec<u8>,
}

/// What a file has, without its frames.
struct Content {
    /// In the order of the file, where their counts never go down.
    claims: Vec<SignedClaim>,
    /// How many frames each track has.
    counts: Vec<u64>,
    /// Whether everything up to the end is as the muxer writes it.
    is_right: bool,
}

struct File<'a, 'input> {
    source: &'a mut AnySource<'input>,
    input: InputHeader,
    /// Without the one of the signatures, which is the last one.
    track_count: usize,
    scale_ns: u64,
}

/// What the segment and its clusters have.
enum Item<'a> {
    /// The start of a cluster.
    Cluster,
    Block(&'a Block),
    Element(Element),
}

impl File<'_, '_> {
    fn hash_start(&mut self, verifier: &impl SignatureVerifier) -> Result<Option<Hash>> {
        Ok(valid(hash_start(self.source, &self.input, verifier))?.flatten())
    }

    /// Goes through the blocks and the other elements, up to the end or to one that is damaged. Returns the position there, and
    /// whether it is the end.
    ///
    /// `f` gets the position of the element, and stops this when it returns `false`.
    fn walk(&mut self, mut f: impl FnMut(&mut AnySource<'_>, u64, Item<'_>) -> Result<bool>) -> Result<(u64, bool)> {
        let mut cursor = Cursor::at(self.input.clusters_position());
        loop {
            let position = cursor.position();
            let goes_on = match valid(cursor.step(self.source, self.input.segment_stop()))? {
                Some(Step::Block(block)) => f(self.source, position, Item::Block(&block))?,
                Some(Step::Cluster) => f(self.source, position, Item::Cluster)?,
                Some(Step::Other(element)) => f(self.source, position, Item::Element(element))?,
                Some(Step::End) => return Ok((position, true)),
                None => return Ok((position, false)),
            };
            if !goes_on {
                return Ok((position, false));
            }
        }
    }

    /// Reads the claims and counts the frames. Returns `None` if the index leads elsewhere, or if there is a text that is not a
    /// signature in their track.
    fn survey(&mut self) -> Result<Option<Content>> {
        let track_count = self.track_count;
        let mut counts = vec![0u64; track_count];
        let mut claims: Vec<SignedClaim> = Vec::new();
        // Their positions, in order.
        let mut elements = Vec::new();
        let mut indexes = Vec::new();
        let mut has_timecode = false;
        let mut are_claims_right = true;
        // A signature has the time of the frame before it, or the latest one when pictures can come after later ones.
        let mut last_timecode = 0;
        let mut descriptions = self.input.tracks.iter().filter_map(|track| track.description.as_ref());
        let is_reordered = descriptions.any(can_reorder);
        let max_duration = DURATION_NS / self.scale_ns.max(1) + 1;
        let mut event_list = EventListChecker::new(self.source, &self.input)?;
        let (end, is_end) = self.walk(|source, position, item| {
            let block = match item {
                Item::Block(block) => block,
                Item::Cluster => {
                    has_timecode = false;
                    elements.push((position, id::CLUSTER));
                    return Ok(true);
                }
                Item::Element(element) => {
                    match element.id {
                        // A second one would change the time of the next frames for some programs.
                        id::TIMECODE if has_timecode => return Ok(false),
                        id::TIMECODE => {
                            has_timecode = true;
                            return Ok(true);
                        }
                        id::PREV_SIZE | other_id::POSITION | other_id::CRC_32 => return Ok(true),
                        id::VOID => {
                            event_list.add_element(source, position, element)?;
                            return Ok(true);
                        }
                        id::CUES | id::SEEK_HEAD => {}
                        _ => return Ok(false),
                    }
                    elements.push((position, element.id));
                    indexes.push(element);
                    return Ok(true);
                }
            };
            if !valid(is_block_simple(source, position, block))?.unwrap_or(false) {
                return Ok(false);
            }
            let track = usize::try_from(block.track - 1).unwrap_or(usize::MAX);
            if let Some(count) = counts.get_mut(track) {
                *count += 1;
                last_timecode = if is_reordered {
                    block.timecode.max(last_timecode)
                } else {
                    block.timecode
                };
                event_list.add_block(source, block)?;
                return Ok(true);
            }
            let range = block.frames[0];
            are_claims_right = track == track_count
                && range.len <= MAX_TEXT_LEN
                && block.additions.is_empty()
                && block.timecode == last_timecode
                && block.duration.is_some_and(|duration| duration <= max_duration);
            if !are_claims_right {
                return Ok(false);
            }
            let mut data = Vec::new();
            source.read_frame(range, &[], &mut data)?;
            let claim = read_claim(&data).filter(|new| {
                let last = claims.last().map(|last| &last.claim);
                new.claim.counts.len() == track_count && last.map_or(true, |last| is_after(&new.claim, last))
            });
            are_claims_right = claim.is_some();
            claims.extend(claim);
            Ok(are_claims_right)
        })?;
        if !are_claims_right || !self.is_index_right(elements, indexes, end)? {
            return Ok(None);
        }
        let mut content = Content {
            claims,
            counts,
            is_right: false,
        };
        if is_end {
            let is_finished = content.claims.last().is_some_and(|last| last.claim.is_end);
            // A player shows the events of the list before it has the signed ones.
            let list = event_list.finish(self.source, &self.input, true)?;
            content.is_right = list != EventListCheck::Wrong && self.is_end_right(end, is_finished)?;
        }
        Ok(Some(content))
    }

    /// Returns how many of the claims are right, from the first one.
    fn verify(&mut self, claims: &[SignedClaim], start: &Hash, verifier: &impl SignatureVerifier) -> Result<usize> {
        /// Last hash of a track, and what it is for.
        struct Chain {
            hash: Hash,
            count: u64,
            /// First claim that is later than this.
            next: usize,
        }

        /// Gives the hash to the claims that need it.
        fn give(chain: &mut Chain, track: usize, claims: &[SignedClaim], hashes: &mut [Vec<(usize, Hash)>]) {
            while claims
                .get(chain.next)
                .is_some_and(|next| next.claim.counts[track] == chain.count)
            {
                hashes[chain.next].push((track, chain.hash));
                chain.next += 1;
            }
        }

        // The tracks can be a little late compared with each other, so a claim waits for all of them.
        let mut hashes: Vec<Vec<(usize, Hash)>> = claims.iter().map(|_| Vec::new()).collect();
        let mut chains = Vec::with_capacity(self.track_count);
        for track in 0..self.track_count {
            let mut chain = Chain {
                hash: *start,
                count: 0,
                next: 0,
            };
            give(&mut chain, track, claims, &mut hashes);
            chains.push(chain);
        }
        let mut right = 0;
        let mut verify = |hashes: &mut [Vec<(usize, Hash)>]| {
            while let Some(found) = hashes.get_mut(right).filter(|found| found.len() == chains_len(claims)) {
                let mut found = std::mem::take(found);
                found.sort_unstable_by_key(|(track, _)| *track);
                let found: Vec<_> = found.into_iter().map(|(_, hash)| hash).collect();
                let SignedClaim { claim, signature } = &claims[right];
                if !verifier.verify(&claim.algorithm, &claim.message(&found, start), signature) {
                    return false;
                }
                right += 1;
            }
            right < claims.len()
        };
        let mut goes_on = verify(&mut hashes);
        let mut data = Vec::new();
        let mut additions = Vec::new();
        if goes_on {
            self.walk(|source, _, item| {
                let Item::Block(block) = item else { return Ok(true) };
                let track = usize::try_from(block.track - 1).unwrap_or(usize::MAX);
                let (Some(chain), Some(range)) = (chains.get_mut(track), block.frames.first()) else {
                    return Ok(true);
                };
                source.read_frame(*range, &[], &mut data)?;
                source.read_additions(&block.additions, &mut additions)?;
                let content = BlockContent {
                    timecode: block.timecode,
                    is_keyframe: block.is_keyframe,
                    duration: block.duration,
                    discard_padding_ns: block.discard_padding_ns,
                    data: &data,
                    additions: &additions,
                };
                chain.hash = content.hash(&chain.hash, verifier);
                chain.count += 1;
                give(chain, track, claims, &mut hashes);
                goes_on = verify(&mut hashes);
                Ok(goes_on)
            })?;
        }
        Ok(right)
    }

    /// Returns the earliest time of the frames that are after these.
    fn first_unsigned_ns(&mut self, counts: &[u64]) -> Result<Option<u64>> {
        let mut left = counts.to_vec();
        let mut earliest: Option<i64> = None;
        self.walk(|_, _, item| {
            let Item::Block(block) = item else { return Ok(true) };
            let track = usize::try_from(block.track - 1).unwrap_or(usize::MAX);
            match left.get_mut(track) {
                Some(0) => earliest = Some(earliest.map_or(block.timecode, |time| time.min(block.timecode))),
                Some(left) => *left -= 1,
                None => {}
            }
            Ok(true)
        })?;
        let to_ns = |timecode| u64::try_from(timecode).unwrap_or(0).saturating_mul(self.scale_ns);
        Ok(earliest.map(to_ns))
    }

    /// Returns whether the seek heads and the cues, with those at the start of the file, lead to what they tell.
    ///
    /// Otherwise, a player that seeks could show what nothing else in the file has. What is after `end` can be missing.
    fn is_index_right(&mut self, later: Vec<(u64, u32)>, later_indexes: Vec<Element>, end: u64) -> Result<bool> {
        let mut elements = Vec::new();
        let mut indexes = Vec::new();
        let mut position = self.input.segment_start;
        while position < self.input.clusters_position() {
            let element = self.source.child(position, self.input.clusters_position())?;
            elements.push((position, element.id));
            if matches!(element.id, id::CUES | id::SEEK_HEAD) {
                indexes.push(element);
            }
            position = element.end;
        }
        elements.extend(later);
        indexes.extend(later_indexes);

        let mut targets = Vec::new();
        for index in indexes {
            let found = if index.id == id::CUES {
                cue_targets(self.source, index)
            } else {
                seek_targets(self.source, index)
            };
            match valid(found)?.flatten() {
                Some(found) => targets.extend(found),
                None => return Ok(false),
            }
        }
        let is_right = |(id, position): (u64, u64)| {
            let position = self.input.segment_start.saturating_add(position);
            let found = elements.binary_search_by_key(&position, |(position, _)| *position);
            position >= end || found.is_ok_and(|index| u64::from(elements[index].1) == id)
        };
        Ok(targets.into_iter().all(is_right))
    }

    /// Returns whether nothing that players look for is after `position`, where the elements that can be read end.
    ///
    /// An element can be cut short there. If the recording is finished, only its index and the list of its events can.
    fn is_end_right(&mut self, mut position: u64, is_finished: bool) -> Result<bool> {
        const IDS: [u32; 10] = [
            id::EBML,
            id::SEGMENT,
            id::CLUSTER,
            id::INFO,
            id::TRACKS,
            id::TAGS,
            id::CHAPTERS,
            id::CUES,
            id::SEEK_HEAD,
            id::ATTACHMENTS,
        ];
        const ID_LEN: usize = 4;

        // The first ID is the one of the element that is cut short.
        let mut skipped = 0;
        if self.input.segment_stop() != Some(position) {
            // The ID can also be cut short.
            if let Some((id, _)) = valid(self.source.read_id(position, None))? {
                let is_right = match id {
                    id::CUES | id::VOID => true,
                    id::CLUSTER | id::TIMECODE | id::PREV_SIZE | id::SIMPLE_BLOCK | id::BLOCK_GROUP => !is_finished,
                    _ => false,
                };
                if !is_right {
                    return Ok(false);
                }
                skipped = 1;
            }
        }
        let mut bytes = vec![0; 64 * 1024];
        while position + ID_LEN as u64 <= self.source.len() {
            let left = usize::try_from(self.source.len() - position).unwrap_or(usize::MAX);
            let len = left.min(bytes.len());
            self.source.read_at(position, &mut bytes[..len])?;
            let is_id = |bytes: &[u8]| IDS.iter().any(|id| bytes == id.to_be_bytes());
            if bytes[..len].windows(ID_LEN).skip(skipped).any(is_id) {
                return Ok(false);
            }
            skipped = 0;
            position += (len - (ID_LEN - 1)) as u64;
        }
        Ok(true)
    }
}

/// How many hashes a claim needs.
fn chains_len(claims: &[SignedClaim]) -> usize {
    claims.first().map_or(0, |first| first.claim.counts.len())
}

fn read_claim(data: &[u8]) -> Option<SignedClaim> {
    let cue = TextCue::parse(data)?;
    if !cue.identifier.is_empty() || !cue.settings.is_empty() {
        return None;
    }
    let (claim, signature) = parse_text(cue.text)?;
    Some(SignedClaim { claim, signature })
}

/// Returns whether a claim can follow another one.
fn is_after(claim: &Claim, last: &Claim) -> bool {
    let is_more = claim.counts.iter().zip(&last.counts).all(|(count, last)| count >= last);
    is_more && claim.time_ns >= last.time_ns && !last.is_end
}

/// Returns whether a block has one frame, and nothing that programs can understand differently.
fn is_block_simple(source: &mut AnySource<'_>, position: u64, block: &Block) -> Result<bool> {
    const BLOCK_HEADER_LEN: u64 = 4;
    const KEYFRAME_FLAG: u8 = 0x80;

    let [frame] = block.frames.as_slice() else {
        return Ok(false);
    };
    let element = source.child(position, source.len())?;
    let (start, keyframe_flag) = if element.id == id::SIMPLE_BLOCK {
        (element.start, KEYFRAME_FLAG)
    } else {
        let mut start = None;
        let mut ids = Vec::new();
        let mut position = element.start;
        while position < element.end {
            let child = source.child(position, element.end)?;
            match child.id {
                id::BLOCK => start = Some(child.start),
                id::BLOCK_ADDITIONS if !are_additions_simple(source, child)? => return Ok(false),
                id::BLOCK_ADDITIONS | id::BLOCK_DURATION | id::REFERENCE_BLOCK | id::DISCARD_PADDING => {}
                _ => return Ok(false),
            }
            if ids.contains(&child.id) {
                return Ok(false);
            }
            ids.push(child.id);
            position = child.end;
        }
        match start {
            Some(start) => (start, 0),
            None => return Ok(false),
        }
    };
    let mut flags = [0];
    source.read_at(start + BLOCK_HEADER_LEN - 1, &mut flags)?;
    Ok(frame.offset == start + BLOCK_HEADER_LEN && flags[0] & !keyframe_flag == 0)
}

/// Returns whether each part of the additional data has one ID and one content.
fn are_additions_simple(source: &mut AnySource<'_>, parent: Element) -> Result<bool> {
    let mut position = parent.start;
    while position < parent.end {
        let more = source.child(position, parent.end)?;
        let mut ids = Vec::new();
        let mut child_position = more.start;
        while child_position < more.end {
            let child = source.child(child_position, more.end)?;
            ids.push(child.id);
            child_position = child.end;
        }
        if more.id != id::BLOCK_MORE || ids != [id::BLOCK_ADD_ID, id::BLOCK_ADDITIONAL] {
            return Ok(false);
        }
        position = more.end;
    }
    Ok(true)
}

/// ID of an element, and its position in the segment.
type Target = (u64, u64);

/// Returns the clusters of the cues, or `None` if they have something else than those of the muxer.
fn cue_targets(source: &mut AnySource<'_>, cues: Element) -> Result<Option<Vec<Target>>> {
    let mut targets = Vec::new();
    // All the parents, up to the one that is read.
    let mut parents = vec![cues];
    let mut position = cues.start;
    while let Some(parent) = parents.last() {
        if position >= parent.end {
            position = parent.end;
            parents.pop();
            continue;
        }
        let element = source.child(position, parent.end)?;
        position = element.end;
        match element.id {
            id::CUE_POINT | id::CUE_TRACK_POSITIONS if parents.len() < 3 => {
                position = element.start;
                parents.push(element);
            }
            id::CUE_CLUSTER_POSITION => targets.push((id::CLUSTER.into(), source.uint(element)?)),
            id::CUE_TIME | id::CUE_TRACK | id::CUE_BLOCK_NUMBER => {}
            _ => return Ok(None),
        }
    }
    Ok(Some(targets))
}

/// Returns the elements of a seek head, or `None` if it has something else than those of the muxer.
fn seek_targets(source: &mut AnySource<'_>, seek_head: Element) -> Result<Option<Vec<Target>>> {
    let mut targets = Vec::new();
    let mut position = seek_head.start;
    while position < seek_head.end {
        let seek = source.child(position, seek_head.end)?;
        position = seek.end;
        match seek.id {
            id::VOID | other_id::CRC_32 => continue,
            id::SEEK => {}
            _ => return Ok(None),
        }
        let target = source.child(seek.start, seek.end)?;
        let place = source.child(target.end, seek.end)?;
        if target.id != id::SEEK_ID || place.id != id::SEEK_POSITION || place.end != seek.end {
            return Ok(None);
        }
        targets.push((source.uint(target)?, source.uint(place)?));
    }
    Ok(Some(targets))
}
