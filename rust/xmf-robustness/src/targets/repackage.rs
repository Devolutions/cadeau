//! Copies between Matroska and MP4.

use std::io::Cursor;

use xmf_media::{matroska_to_movie, movie_to_matroska, MatroskaOptions, RepackageError};
use xmf_mp4::file::{Layout, WriteError};
use xmf_webm::UnsupportedTracks;

use super::webm::Twice;

/// Copies the file to the other format, then back.
pub(crate) fn repackage(data: &[u8]) {
    let (choice, file) = data.split_first().unwrap_or((&0, &[]));
    let unsupported = if choice & 1 == 0 {
        UnsupportedTracks::LeaveOut
    } else {
        UnsupportedTracks::Refuse
    };
    let mut options = MatroskaOptions::default();
    options.is_webm = choice & 2 != 0;
    options.unsupported = unsupported;
    options.cues_room = (choice & 4 != 0).then_some(100);
    if let Some(copy) = to_mp4(file, unsupported, choice & 8 == 0) {
        let copy = to_matroska(&copy, options);
        if let Some(copy) = copy {
            to_mp4(&copy, unsupported, false);
        }
    } else if let Some(copy) = to_matroska(file, options) {
        // A file without any packet has nothing to copy.
        let copy = to_mp4(&copy, UnsupportedTracks::LeaveOut, false);
        if let Some(copy) = copy {
            to_matroska(&copy, options);
        }
    }
}

fn to_mp4(file: &[u8], unsupported: UnsupportedTracks, has_zlib: bool) -> Option<Vec<u8>> {
    let mut reader = xmf_webm::Reader::new_matroska(Cursor::new(file)).ok()?;
    if has_zlib {
        reader.set_zlib_decoder(Twice);
    }
    let (mut movie, left_out) = matroska_to_movie(&mut reader, Cursor::new(file), unsupported).ok()?;
    assert!(left_out.len() <= 2 * file.len(), "more is left out than what there is");
    let layout = if has_zlib {
        Layout::IndexFirst
    } else {
        Layout::Fragments { min_duration_ns: 0 }
    };
    let copy = match movie.write(Vec::new(), layout) {
        Ok(copy) => copy,
        Err(WriteError::NoPackets | WriteError::TooLarge) => return None,
        Err(error) => panic!("the packets are not copied: {error}"),
    };
    assert!(copy.len() <= 512 * file.len() + 4096, "{} bytes", copy.len());
    let mut reader = xmf_mp4::file::Reader::new(Cursor::new(&copy[..])).expect("the copy is valid");
    while let Some(packet) = reader.next_packet().expect("the packets are in the file") {
        assert!(packet.data.len() <= file.len() * 2 + 65_536, "a packet is too large");
    }
    Some(copy)
}

fn to_matroska(file: &[u8], options: MatroskaOptions) -> Option<Vec<u8>> {
    let mut reader = xmf_mp4::file::Reader::new(Cursor::new(file)).ok()?;
    let copy = match movie_to_matroska(&mut reader, Cursor::new(Vec::new()), options) {
        Ok((copy, _)) => copy.into_inner(),
        Err(RepackageError::Write(error)) => panic!("the packets are not copied: {error}"),
        Err(_) => return None,
    };
    assert!(copy.len() <= 64 * file.len() + 4096, "{} bytes", copy.len());
    let mut reader = xmf_webm::Reader::new_matroska(Cursor::new(&copy[..])).expect("the copy is valid");
    while let Some(packet) = reader.next_frame().expect("the packets are in the file") {
        assert!(
            packet.frame.data.len() <= file.len() * 2 + 65_536,
            "a packet is too large"
        );
    }
    Some(copy)
}
