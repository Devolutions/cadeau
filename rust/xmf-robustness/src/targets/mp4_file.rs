//! What reads any MP4 file.

use std::io::Cursor;

use xmf_mp4::file::{Packet, Reader};

use crate::input::Input;

/// Reads all the packets, then moves around.
pub(crate) fn mp4_file(data: &[u8]) {
    let mut input = Input(data);
    let count = usize::from(input.byte() % 24);
    let mut calls = Input(input.take(3 * count));
    let file = input.0;
    let Ok(mut reader) = Reader::new(Cursor::new(file)) else {
        return;
    };
    let _ = (
        reader.duration_ns(),
        reader.damage().map(ToString::to_string),
        reader.info(),
    );
    let mut total = 0;
    for track in reader.tracks() {
        total += track.packet_count() as usize;
        assert!(track.data_len() <= file.len() as u64, "more data than the file has");
        for entry in &track.entries {
            assert!(entry.as_bytes().len() <= file.len());
            let config_len = entry.decoder_config().map_or(0, |config| config.len());
            // Some have a mark at the start that is not in the file.
            assert!(config_len <= file.len() + 8, "a configuration of {config_len} bytes");
            let _ = (
                entry.codec().to_string(),
                entry.is_encrypted(),
                entry.dimensions(),
                entry.colour(),
                entry.pixel_aspect_ratio(),
                entry.clean_aperture(),
                entry.mastering_display(),
                entry.content_light(),
                entry.audio(),
            );
        }
        let _ = (
            track.display.rotation(),
            track.has_only_key_frames(),
            track.is_external(),
        );
    }
    assert!(total <= 2 * file.len(), "{total} packets in {} bytes", file.len());

    let track_count = reader.tracks().len();
    let mut last_times = vec![i64::MIN; track_count];
    let mut read = 0;
    while let Some(packet) = reader.next_packet().expect("the packets are in the file") {
        check(&packet, file);
        assert!(packet.decode_time >= last_times[packet.track], "a track goes back");
        last_times[packet.track] = packet.decode_time;
        read += 1;
    }
    assert_eq!(read, total, "packets are missing");

    for _ in 0..count {
        let kind = calls.byte();
        if kind % 2 == 0 {
            reader.set_track_enabled(usize::from(kind >> 2), kind & 2 == 0);
            for _ in 0..calls.u16() {
                let Some(packet) = reader.next_packet().expect("the packets are in the file") else {
                    break;
                };
                check(&packet, file);
            }
        } else {
            let time_ns = i64::from(calls.u16()) << (kind >> 2);
            let found = reader.seek(time_ns);
            assert_eq!(reader.seek(time_ns), found, "the same time again");
        }
    }
}

fn check(packet: &Packet<'_>, file: &[u8]) {
    let start = usize::try_from(packet.offset).expect("the packet is in the file");
    assert_eq!(packet.data, &file[start..][..packet.data.len()]);
}
