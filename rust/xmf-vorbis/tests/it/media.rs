//! Reads Ogg files.

use std::collections::HashMap;

pub(crate) struct Stream {
    pub(crate) headers: [Vec<u8>; 3],
    pub(crate) packets: Vec<Vec<u8>>,
}

impl Stream {
    /// The headers as they are in WebM.
    pub(crate) fn private_data(&self) -> Vec<u8> {
        let mut data = vec![2];
        for header in &self.headers[..2] {
            data.resize(data.len() + header.len() / 255, 255);
            data.push((header.len() % 255) as u8);
        }
        data.extend(self.headers.concat());
        data
    }
}

/// Reads the streams of a file, without checking it. The end of the file can be missing.
pub(crate) fn read_ogg(mut file: &[u8]) -> Vec<Stream> {
    let mut packets: Vec<Vec<Vec<u8>>> = Vec::new();
    // For each serial number, the stream and the start of a packet.
    let mut open: HashMap<[u8; 4], (usize, Vec<u8>)> = HashMap::new();
    while file.len() >= 27 && file.starts_with(b"OggS") {
        let serial: [u8; 4] = file[14..18].try_into().expect("four bytes");
        let count = usize::from(file[26]);
        let Some(lengths) = file.get(27..27 + count) else {
            break;
        };
        let len: usize = lengths.iter().map(|&len| usize::from(len)).sum();
        let Some(mut data) = file.get(27 + count..27 + count + len) else {
            break;
        };
        let is_first = file[5] & 2 != 0;
        if is_first {
            open.insert(serial, (packets.len(), Vec::new()));
            packets.push(Vec::new());
        }
        let (stream, partial) = open.get_mut(&serial).expect("a first page");
        for &len in lengths {
            let (part, rest) = data.split_at(len.into());
            data = rest;
            partial.extend(part);
            if len < 255 {
                packets[*stream].push(std::mem::take(partial));
            }
        }
        file = &file[27 + count + len..];
    }
    let is_vorbis = |packets: &Vec<Vec<u8>>| packets.len() > 3 && packets[0].starts_with(b"\x01vorbis");
    let streams = packets.into_iter().filter(is_vorbis).map(|mut packets| {
        let rest = packets.split_off(3);
        Stream {
            headers: packets.try_into().expect("three packets"),
            packets: rest,
        }
    });
    streams.collect()
}
