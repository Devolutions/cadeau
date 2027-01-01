//! Encryption of any MP4 file.

use std::io::Cursor;

use xmf_mp4::file::{BlockCipher, Encryption, KeyId, Layout, Movie, Reader, WriteError};

use crate::input::Input;

const NEW_ID: KeyId = [0xA5; 16];

/// A cipher that is quick and hides nothing, but that changes each block in its own way.
#[derive(Clone, Copy)]
pub(crate) struct Toy(pub(crate) u8);

impl BlockCipher for Toy {
    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        for block in blocks {
            block.rotate_left(3);
            for byte in block {
                *byte = byte.wrapping_mul(5).wrapping_add(self.0);
            }
        }
    }

    fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        for block in blocks {
            for byte in &mut *block {
                // 205 * 5 is 1 modulo 256.
                *byte = byte.wrapping_sub(self.0).wrapping_mul(205);
            }
            block.rotate_right(3);
        }
    }
}

/// Reads the file with its keys, encrypts it again, and reads the result.
pub(crate) fn mp4_encrypted(data: &[u8]) {
    let mut input = Input(data);
    let choice = input.byte();
    let file = input.0;
    let open = |file| {
        let mut reader = Reader::new(Cursor::new(file)).ok()?;
        for id in reader.key_ids() {
            reader.add_key(id, Toy(id[0]));
        }
        Some(reader)
    };
    let Some(mut reader) = open(file) else {
        return;
    };
    while let Some(packet) = reader.next_packet().expect("a slice does not fail") {
        assert!(packet.data.len() <= file.len());
    }

    let layout = match choice & 3 {
        0 => Layout::IndexFirst,
        1 => Layout::IndexLast,
        _ => Layout::Fragments {
            min_duration_ns: 1_000_000_000,
        },
    };
    // Without the keys, the copy is still encrypted in the same way.
    if let Ok(reader) = Reader::new(Cursor::new(file)) {
        let ids = reader.key_ids();
        let mut movie = reader.into_movie();
        if let Some(copy) = write(&mut movie, layout, file.len()) {
            let copy = Reader::new(Cursor::new(&copy[..])).expect("the copy is valid");
            assert!(copy.key_ids().iter().all(|id| ids.contains(id)), "a new key");
        }
    }

    let Some(mut movie) = open(file).map(Reader::into_movie) else {
        return;
    };
    movie.decrypt();
    let clear = write(&mut movie, layout, file.len());
    let encryption = if choice & 4 == 0 {
        Encryption::cenc(NEW_ID, u64::from(choice).wrapping_neg())
    } else {
        Encryption::cbcs(NEW_ID, [choice; 16])
    };
    movie.encrypt(encryption, Toy(choice));
    let encrypted = write(&mut movie, layout, file.len());
    assert_eq!(clear.is_some(), encrypted.is_some(), "only one of them can be written");
    let (Some(clear), Some(encrypted)) = (clear, encrypted) else {
        return;
    };
    let mut reader = Reader::new(Cursor::new(&encrypted[..])).expect("the copy is valid");
    assert!(reader.key_ids().iter().all(|id| *id == NEW_ID), "an old key is left");
    reader.add_key(NEW_ID, Toy(choice));
    let mut expected = Reader::new(Cursor::new(&clear[..])).expect("the copy is valid");
    assert!(expected.key_ids().is_empty(), "it is still encrypted");
    assert_eq!(read_tracks(&mut reader), read_tracks(&mut expected));
}

fn write(movie: &mut Movie<Cursor<&[u8]>>, layout: Layout, len: usize) -> Option<Vec<u8>> {
    match movie.write(Vec::new(), layout) {
        Ok(copy) => {
            // Several packets can have the same data, and each part of a picture has its sizes.
            assert!(copy.len() <= 2048 * len + 1024, "{} bytes from {len}", copy.len());
            Some(copy)
        }
        Err(
            WriteError::NoPackets
            | WriteError::External
            | WriteError::Encrypted
            | WriteError::MissingKey(_)
            | WriteError::TooLarge,
        ) => None,
        Err(error) => panic!("the packets are not copied: {error}"),
    }
}

/// Data of each track. Sound without compression can be in other packets.
fn read_tracks(reader: &mut Reader<Cursor<&[u8]>>) -> Vec<Vec<u8>> {
    let mut tracks = vec![Vec::new(); reader.tracks().len()];
    while let Some(packet) = reader.next_packet().expect("a slice does not fail") {
        tracks[packet.track].extend_from_slice(packet.data);
    }
    tracks
}
