//! When frames are ready, and what they give.

use core::mem::size_of;

use xmf_h264::{access_units, Decoder, DecoderConfig, Frame};

use crate::media::{decode_packets, fixture, Decoded, FIXTURES};

#[test]
fn planes_have_the_size_of_the_frame() {
    let data = fixture(FIXTURES[0]);
    let mut decoder = Decoder::default();
    decoder
        .decode(access_units(&data).next().expect("there is a packet"))
        .expect("the packet is valid");
    decoder.flush();
    let frame = decoder.next_frame().expect("there is a frame");
    assert_eq!((frame.width(), frame.height()), (320, 192));
    let sizes = frame.planes().map(|plane| (plane.width(), plane.height()));
    assert_eq!(sizes, [(320, 192), (160, 96), (160, 96)]);
    for plane in frame.planes() {
        assert_eq!(plane.rows().len(), plane.height() as usize);
        assert!(plane.rows().all(|row| row.len() == plane.width() as usize));
        // The last row has no padding after it.
        let len = plane.stride() * (plane.height() as usize - 1) + plane.width() as usize;
        assert_eq!(plane.data().len(), len);
    }
    assert!(!frame.color().full_range);
}

/// Without reordering, each packet gives its frame.
#[test]
fn baseline_streams_have_no_delay() {
    let data = fixture(FIXTURES[0]);
    let mut decoder = Decoder::default();
    for packet in access_units(&data) {
        decoder.decode(packet).expect("the packet is valid");
        assert!(decoder.next_frame().is_some());
        assert!(decoder.next_frame().is_none());
    }
}

/// Each packet gives its frame, and those that come too late say so. Without them, the order is right.
#[test]
fn low_delay_gives_each_frame_at_once() {
    for stream in FIXTURES {
        let data = fixture(stream);
        let mut decoder = Decoder::default();
        let mut in_order = Vec::new();
        for packet in access_units(&data) {
            decoder.decode(packet).expect("the packet is valid");
            in_order.extend(core::iter::from_fn(|| decoder.next_frame()));
        }
        decoder.flush();
        in_order.extend(core::iter::from_fn(|| decoder.next_frame()));
        assert!(in_order.iter().all(|frame| !frame.is_late()));

        let mut decoder = Decoder::new(DecoderConfig {
            low_delay: true,
            ..DecoderConfig::default()
        });
        // Position in output order of the last frame that is not late.
        let mut last = None;
        let mut late = 0;
        for packet in access_units(&data) {
            decoder.decode(packet).expect("the packet is valid");
            let frame = decoder.next_frame().expect("the frame is ready");
            assert!(decoder.next_frame().is_none());
            let position = in_order.iter().position(|other| *other == frame);
            assert!(position.is_some());
            // Two frames can be the same.
            if position != last {
                assert_eq!(frame.is_late(), position < last);
            }
            late += usize::from(frame.is_late());
            last = last.max(position);
        }
        decoder.flush();
        assert!(decoder.next_frame().is_none());
        assert_eq!(late > 0, stream.name.contains("Bframe"), "{}", stream.name);
    }
}

/// The decoder reuses the memory of frames, but not while there are clones of them.
#[test]
fn frames_can_be_kept() {
    let data = fixture(FIXTURES[0]);
    let decode = |keeps: bool| {
        let mut decoder = Decoder::default();
        let mut frames = Vec::new();
        let mut copies = Vec::new();
        for packet in access_units(&data) {
            decoder.decode(packet).expect("the packet is valid");
            let frame = decoder.next_frame().expect("there is a frame");
            copies.push(copy(&frame));
            if keeps {
                frames.push(frame);
            }
        }
        drop(decoder);
        (frames, copies)
    };
    let (frames, copies) = decode(true);
    assert_eq!(frames.iter().map(copy).collect::<Vec<_>>(), copies);
    assert_eq!(decode(false).1, copies);
    assert_eq!(frames[0], frames[0].clone());
    assert_ne!(frames[0], frames[8]);
}

fn copy(frame: &Frame) -> Vec<u8> {
    frame
        .planes()
        .iter()
        .flat_map(|plane| plane.rows())
        .flatten()
        .copied()
        .collect()
}

/// The parameter sets are in the configuration, and the units have a size instead of a start code.
#[test]
fn mp4_packets_give_the_same_frames() {
    const SEQUENCE_SET: u8 = 7;
    const PICTURE_SET: u8 = 8;
    for stream in FIXTURES {
        let data = fixture(stream);
        for size_len in [1, 2, 4u8] {
            let mut sets = [Vec::new(), Vec::new()];
            let mut packets = Vec::new();
            for packet in access_units(&data) {
                let mut converted = Vec::new();
                for unit in units(packet) {
                    match unit[0] & 31 {
                        SEQUENCE_SET => sets[0] = unit.to_vec(),
                        PICTURE_SET => sets[1] = unit.to_vec(),
                        _ => {
                            converted.extend_from_slice(
                                &unit.len().to_be_bytes()[size_of::<usize>() - usize::from(size_len)..],
                            );
                            converted.extend_from_slice(unit);
                        }
                    }
                }
                packets.push(converted);
            }
            if size_len == 1 && packets.iter().any(|packet| packet.len() > 255) {
                continue;
            }
            let mut configuration = vec![1, sets[0][1], sets[0][2], sets[0][3], 0xfc | (size_len - 1)];
            for (set, count) in sets.iter().zip([0xe1, 1]) {
                configuration.push(count);
                configuration.extend_from_slice(&u16::try_from(set.len()).expect("small set").to_be_bytes());
                configuration.extend_from_slice(set);
            }
            let mut decoder = Decoder::default();
            decoder.configure(&configuration).expect("the configuration is valid");
            let frames = decode_packets(&mut decoder, &packets);
            assert_eq!(
                frames,
                Decoded::expected(stream),
                "{}, sizes of {size_len} bytes",
                stream.name
            );
        }
    }
}

/// The NAL units of a packet with start codes.
fn units(packet: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = (0..packet.len().saturating_sub(2))
        .filter(|&i| packet[i..i + 3] == [0, 0, 1])
        .collect();
    let ends = starts.iter().skip(1).copied().chain([packet.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| {
            let unit = &packet[start + 3..end];
            let len = unit.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
            &unit[..len]
        })
        .collect()
}
