//! What reads any MP4 file.

use std::io::Cursor;

use xmf_mp4::file::{CutStart, Layout, Movie, Packet, Reader, SplitLimits, Track, WriteError};

use crate::input::Input;

/// The packets of each track: duration, whether it is a key frame, and data.
type Packets = Vec<Vec<(u64, bool, Vec<u8>)>>;

/// Copies the file, and reads the copy.
pub(crate) fn mp4_copy(data: &[u8]) {
    let mut input = Input(data);
    let layout = match input.byte() % 3 {
        0 => Layout::IndexFirst,
        1 => Layout::IndexLast,
        _ => Layout::Fragments {
            min_duration_ns: 1 << (input.byte() % 40),
        },
    };
    let file = input.0;
    let Ok(mut reader) = Reader::new(Cursor::new(file)) else {
        return;
    };
    let mut packets = read_all(&mut reader);
    // The durations of fragments are on 31 bits. The times that follow then change too.
    let is_too_long = |track: &Track| track.duration() > u64::from(u32::MAX / 2);
    let has_durations = !(matches!(layout, Layout::Fragments { .. }) && reader.tracks().iter().any(is_too_long));
    let mut movie = reader.into_movie();
    let copy = match movie.write(Vec::new(), layout) {
        Ok(copy) => copy,
        Err(WriteError::NoPackets) => {
            assert!(packets.iter().all(Vec::is_empty), "there are packets");
            return;
        }
        Err(WriteError::External | WriteError::Encrypted | WriteError::TooLarge) => return,
        Err(error) => panic!("the packets are not copied: {error}"),
    };
    assert!(
        copy.len() <= 512 * file.len() + 1024,
        "{} bytes from {}",
        copy.len(),
        file.len()
    );
    let mut reader = Reader::new(Cursor::new(&copy[..])).expect("the copy is valid");
    let mut copied = read_all(&mut reader);
    if !has_durations {
        let all = packets.iter_mut().chain(&mut copied).flatten();
        all.for_each(|(duration, ..)| *duration = 0);
    }
    if packets.iter().map(Vec::len).sum::<usize>() > copy.len() / 2 {
        // The reader does not accept so many empty packets.
        return;
    }
    assert_eq!(copied.len(), packets.len(), "tracks are missing");
    for (track, (packets, copied)) in packets.iter().zip(&copied).enumerate() {
        assert_eq!(copied.len(), packets.len(), "packets of track {track}, {layout:?}");
        let changed = packets.iter().zip(copied).position(|(packet, copied)| packet != copied);
        if let Some(position) = changed {
            let describe = |(duration, is_keyframe, data): &(u64, bool, Vec<u8>)| (*duration, *is_keyframe, data.len());
            let (packet, copied) = (describe(&packets[position]), describe(&copied[position]));
            panic!("packet {position} of track {track} was {packet:?}, and is {copied:?}, {layout:?}");
        }
    }
}

/// Cuts the file, joins it with itself, and splits it. Reads the results.
pub(crate) fn mp4_edit(data: &[u8]) {
    let mut input = Input(data);
    let (choice, start, len) = (input.byte(), input.u16(), input.u16());
    let file = input.0;
    let open = || Reader::new(Cursor::new(file)).ok().map(Reader::into_movie);
    let Some(mut movie) = open() else {
        return;
    };
    let duration_ns = movie.duration_ns();
    // From 1 ns to an hour.
    let unit = 1u64 << (choice >> 3);
    let start_ns = u64::from(start).saturating_mul(unit);
    let end_ns = (len > 0).then(|| start_ns.saturating_add(u64::from(len).saturating_mul(unit)));
    let mode = if choice & 1 == 0 {
        CutStart::KeyFrame
    } else {
        CutStart::Exact
    };
    if choice & 2 == 0 {
        match movie.cut(start_ns, end_ns, mode) {
            Some(part) => {
                assert!(part.start_ns < part.end_ns, "an empty part");
                assert!(
                    part.start_ns <= start_ns.saturating_add(1_000_000_000),
                    "it starts later"
                );
            }
            None => assert_eq!(movie.duration_ns(), duration_ns, "the movie has changed"),
        }
    }
    if choice & 4 == 0 {
        let count: usize = movie.tracks().map(|track| track.packet_count() as usize).sum();
        if let Some(other) = open() {
            if movie.append(other).is_ok() {
                let joined: usize = movie.tracks().map(|track| track.packet_count() as usize).sum();
                assert!(joined >= count, "packets are lost");
            }
        }
        check_edit(&mut movie, file.len());
    } else {
        const MAX_PARTS: usize = 8;
        let limits = SplitLimits {
            max_duration_ns: (start > 0).then_some(start_ns),
            max_size: (len > 0).then_some(len.into()),
        };
        let result = movie.split(limits, |number| {
            if number > MAX_PARTS {
                return Err(WriteError::TooLarge);
            }
            Ok(Vec::new())
        });
        assert!(
            !matches!(result, Err(WriteError::Read(_))),
            "the packets are in the file"
        );
    }
}

/// Writes a file that was changed, and reads the result.
fn check_edit(movie: &mut Movie<Cursor<&[u8]>>, len: usize) {
    let copy = match movie.write(Vec::new(), Layout::IndexFirst) {
        Ok(copy) => copy,
        Err(WriteError::NoPackets | WriteError::External | WriteError::Encrypted | WriteError::TooLarge) => return,
        Err(error) => panic!("the packets are not copied: {error}"),
    };
    assert!(copy.len() <= 1024 * len + 1024, "{} bytes from {len}", copy.len());
    let mut reader = Reader::new(Cursor::new(&copy[..])).expect("the copy is valid");
    read_all(&mut reader);
}

/// Reads the packets of each track. Those of sound without compression become one, since their limits depend on where they are in the file.
fn read_all(reader: &mut Reader<Cursor<&[u8]>>) -> Packets {
    let is_pcm = |track: &Track| track.entries.iter().any(|entry| entry.pcm_format().is_some());
    let is_pcm: Vec<bool> = reader.tracks().iter().map(is_pcm).collect();
    let mut packets: Packets = vec![Vec::new(); is_pcm.len()];
    while let Some(packet) = reader.next_packet().expect("the packets are in the file") {
        let duration = u64::from(packet.duration);
        let track = &mut packets[packet.track];
        match track.last_mut() {
            Some((total, true, data)) if is_pcm[packet.track] && packet.is_keyframe => {
                *total += duration;
                data.extend_from_slice(packet.data);
            }
            _ => track.push((duration, packet.is_keyframe, packet.data.to_vec())),
        }
    }
    packets
}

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
