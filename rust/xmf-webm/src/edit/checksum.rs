//! Checks the CRC-32 that Matroska files can have at the start of their elements.

use std::io::{Read, Seek};

use super::repair::{Problem, ProblemKind};
use crate::ebml::{id, other_id};
use crate::parse::{find_segment_start, AnySource, Element, ParseError, Source};

/// How much is read at once.
const BUFFER_LEN: usize = 64 * 1024;

/// Most problems that are returned.
const MAX_PROBLEMS: usize = 1_000;

const CHECKSUM_LEN: usize = 4;

const TABLE: [u32; 256] = table();

/// Checks the checksums of a WebM or Matroska file: those of its index, tracks, tags, attached files and so on, and those of its
/// clusters.
///
/// FFmpeg writes them in Matroska files, also for the frames, and MKVToolNix only for some parts. This crate never does. A file
/// without a problem can thus still have damaged frames. At most 1,000 problems are returned, all of the kind [`ProblemKind::WrongChecksum`], and their times are 0.
///
/// This reads all that has a checksum. It stops without an error at the first element that cannot be read, which
/// [`Recovery`](super::Recovery) finds.
///
/// # Errors
///
/// Fails when the input fails, and when this is not such a file.
pub fn check_checksums(file: impl Read + Seek) -> Result<Vec<Problem>, ParseError> {
    let mut source = Source::new(file)?;
    let (mut position, stop) = find_segment_start(&mut source)?;
    let end = stop.unwrap_or_else(|| source.len());
    let mut problems = Vec::new();
    while position < end && problems.len() < MAX_PROBLEMS {
        match next_element(&mut source, position, end) {
            Ok(Next::Whole(element)) => {
                if is_wrong(&mut source, element)? {
                    let size = element.end - position;
                    problems.push(Problem::new(ProblemKind::WrongChecksum, position, size, 0));
                }
                position = element.end;
            }
            // What is in it comes next. It has no checksum, since its writer did not know its end.
            Ok(Next::Unfinished { payload }) => position = payload,
            Err(ParseError::Io(error)) => return Err(ParseError::Io(error)),
            Err(_) => break,
        }
    }
    Ok(problems)
}

enum Next {
    Whole(Element),
    Unfinished { payload: u64 },
}

fn next_element(source: &mut AnySource<'_>, position: u64, end: u64) -> Result<Next, ParseError> {
    let (_, size_offset) = source.read_id(position, Some(end))?;
    let size = source.read_size(size_offset, Some(end))?;
    if size.is_unknown {
        return Ok(Next::Unfinished { payload: size.payload });
    }
    source.child(position, end).map(Next::Whole)
}

/// Whether an element has a checksum that is not the one of its content. The checksum is always the first child.
fn is_wrong(source: &mut AnySource<'_>, element: Element) -> Result<bool, ParseError> {
    const CONTAINERS: [u32; 8] = [
        id::SEEK_HEAD,
        id::INFO,
        id::TRACKS,
        id::CUES,
        id::CLUSTER,
        id::TAGS,
        id::CHAPTERS,
        id::ATTACHMENTS,
    ];

    if !CONTAINERS.contains(&element.id) || element.len() == 0 {
        return Ok(false);
    }
    let first = match source.child(element.start, element.end) {
        Ok(first) if first.id == other_id::CRC_32 && first.len() == CHECKSUM_LEN as u64 => first,
        Err(ParseError::Io(error)) => return Err(ParseError::Io(error)),
        _ => return Ok(false),
    };
    let mut expected = [0; CHECKSUM_LEN];
    source.read_at(first.start, &mut expected)?;

    let mut buffer = vec![0; BUFFER_LEN];
    let mut position = first.end;
    let mut crc = u32::MAX;
    while position < element.end {
        let len = usize::try_from(element.end - position).map_or(BUFFER_LEN, |left| left.min(BUFFER_LEN));
        source.read_at(position, &mut buffer[..len])?;
        crc = update(crc, &buffer[..len]);
        position += len as u64;
    }
    Ok(!crc != u32::from_le_bytes(expected))
}

/// Adds bytes to a CRC-32, the same one as in PNG and ZIP files.
fn update(crc: u32, data: &[u8]) -> u32 {
    data.iter().fold(crc, |crc, byte| {
        crc >> 8 ^ TABLE[usize::from(crc.to_le_bytes()[0] ^ byte)]
    })
}

const fn table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    let mut number = 0;
    while index < table.len() {
        let mut value = number;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 0 {
                value >> 1
            } else {
                value >> 1 ^ 0xEDB8_8320
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
        number += 1;
    }
    table
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::ebml::put_bytes;

    /// An element whose checksum is that of `content`.
    fn with_checksum(id: u32, content: &[u8]) -> Vec<u8> {
        let mut payload = Vec::new();
        put_bytes(
            &mut payload,
            other_id::CRC_32,
            &(!update(u32::MAX, content)).to_le_bytes(),
        );
        payload.extend_from_slice(content);
        let mut element = Vec::new();
        put_bytes(&mut element, id, &payload);
        element
    }

    #[test]
    fn wrong_checksums_are_found() {
        let mut start = Vec::new();
        put_bytes(&mut start, id::EBML, &[0x42, 0x82, 0x84, b'w', b'e', b'b', b'm']);
        // The sizes of the segment and of the first cluster are unknown.
        start.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0xFF]);
        let info = with_checksum(id::INFO, &[0xEC, 0x81, 7]);
        let cluster = with_checksum(id::CLUSTER, &[0xE7, 0x81, 9]);
        let file = [
            &start,
            &info[..],
            &[0x1F, 0x43, 0xB6, 0x75, 0xFF, 0xE7, 0x81, 0],
            &cluster,
        ]
        .concat();
        assert_eq!(check_checksums(Cursor::new(&file)).expect("the file is valid"), []);

        let mut damaged = file.clone();
        let last = damaged.len() - 1;
        damaged[last] ^= 1;
        damaged[start.len() + info.len() - 1] ^= 1;
        let problems = check_checksums(Cursor::new(&damaged)).expect("the file can be read");
        let places: Vec<_> = problems.iter().map(|problem| (problem.offset, problem.size)).collect();
        let offsets = [start.len(), file.len() - cluster.len()].map(|offset| offset as u64);
        assert_eq!(
            places,
            [(offsets[0], info.len() as u64), (offsets[1], cluster.len() as u64)]
        );
        // The rest cannot be read.
        assert_eq!(
            check_checksums(Cursor::new(&damaged[..last]))
                .expect("the start can be read")
                .len(),
            1
        );
    }

    #[test]
    fn checksum_is_the_usual_one() {
        assert_eq!(!update(u32::MAX, b"123456789"), 0xCBF4_3926);
    }
}
