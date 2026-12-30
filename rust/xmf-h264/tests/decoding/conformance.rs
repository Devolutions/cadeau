//! Compares the frames with those of openh264, from their MD5.

use std::thread;

use xmf_h264::{access_units, Decoder};

use crate::media::{decode, fixture, read, streams_folder, Decoded, FIXTURES, TEMPORAL_DIRECT, WITHOUT_BASE_LAYER};

#[test]
fn fixtures_decode_like_openh264() {
    for stream in FIXTURES {
        assert_eq!(decode(&fixture(stream)), Decoded::expected(stream), "{}", stream.name);
    }
}

#[test]
fn temporal_direct_prediction_follows_the_specification() {
    let Some(folder) = streams_folder() else {
        return;
    };
    thread::scope(|scope| {
        for stream in TEMPORAL_DIRECT {
            let folder = &folder;
            scope.spawn(move || {
                let decoded = decode(&read(&folder.join(stream.name)));
                assert_eq!(decoded, Decoded::expected(stream), "{}", stream.name);
            });
        }
    });
}

#[test]
fn stream_without_a_base_layer_has_no_frames() {
    let Some(folder) = streams_folder() else {
        return;
    };
    let decoded = decode(&read(&folder.join(WITHOUT_BASE_LAYER)));
    assert_eq!((decoded.frames, decoded.result), (0, Ok(())));
}

/// The same with a stream of the repository, whose slices become those of another layer.
#[test]
fn slices_of_other_layers_are_ignored() {
    const HEADER_AND_IDR: u8 = 0x65;
    const SLICE_OF_A_LAYER: u8 = 0x74;
    let data = fixture(FIXTURES[0]);
    let mut packet = access_units(&data).next().expect("there is a packet").to_vec();
    let is_idr = |code: &[u8]| code[..3] == [0, 0, 1] && code[3] == HEADER_AND_IDR;
    let start = packet.windows(4).position(is_idr).expect("there is an IDR picture");
    packet[start + 3] = SLICE_OF_A_LAYER;

    let mut decoder = Decoder::default();
    assert_eq!(decoder.decode(&packet), Ok(()));
    decoder.flush();
    assert_eq!(decoder.next_frame(), None);
}
