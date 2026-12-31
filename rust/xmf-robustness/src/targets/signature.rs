//! Signed recordings.

use std::io::Cursor;
use std::sync::OnceLock;

use xmf_webm::{check_signatures, ParseError, Reader, Recovery, SegmentHeader, SignatureResult};

use crate::input::Input;
use crate::seeds::{signed_recordings, TestCipher, TestKey, KEY_ID};

/// Time, whether it is a key frame, duration, silence to remove, data, and data beside it.
type Frame = (u64, bool, Option<u64>, Option<i64>, Vec<u8>, Vec<(u64, Vec<u8>)>);

/// What a reader gives, except the signatures.
struct Content {
    header: SegmentHeader,
    /// For each track, up to the first error.
    frames: Vec<Vec<Frame>>,
    is_damaged: bool,
}

fn open(file: &[u8]) -> Result<Reader<Cursor<&[u8]>>, ParseError> {
    let mut reader = Reader::new(Cursor::new(file))?;
    reader.add_cipher(KEY_ID, TestCipher(1));
    Ok(reader)
}

/// Also returns whether there is an error, where it stops.
fn read_frames(reader: &mut Reader<Cursor<&[u8]>>) -> (Vec<Vec<Frame>>, bool) {
    let mut frames = vec![Vec::new(); reader.header().tracks.len()];
    let is_damaged = loop {
        let packet = match reader.next_frame() {
            Ok(Some(packet)) => packet,
            Ok(None) => break false,
            Err(_) => break true,
        };
        let frame = packet.frame;
        let additions = packet
            .additions
            .iter()
            .map(|addition| (addition.id, addition.data.clone()));
        frames[usize::from(frame.track.get()) - 1].push((
            frame.timestamp_ns,
            frame.is_keyframe,
            packet.duration_ns,
            frame.discard_padding_ns,
            frame.data.to_vec(),
            additions.collect(),
        ));
    };
    // The signatures.
    frames.pop();
    (frames, is_damaged)
}

fn read(file: &[u8]) -> Result<Content, ParseError> {
    let mut reader = open(file)?;
    let mut header = reader.header().clone();
    // The names of the programs are not signed.
    header.muxing_app.clear();
    header.writing_app.clear();
    let (frames, is_damaged) = read_frames(&mut reader);
    Ok(Content {
        header,
        frames,
        is_damaged,
    })
}

/// Checks that what is proven is really what was signed. Returns the result.
fn check(file: &[u8], seek_ns: u64) -> Option<SignatureResult> {
    static SIGNED: OnceLock<Vec<Content>> = OnceLock::new();

    let result = check_signatures(Cursor::new(file), &TestKey).ok()?;
    let is_complete = result.result == SignatureResult::Complete;
    if !is_complete && result.result != SignatureResult::EndMissing {
        return Some(result.result);
    }
    let signed = SIGNED.get_or_init(|| {
        let read = |(file, _): (Vec<u8>, bool)| read(&file).expect("the recording is valid");
        signed_recordings().into_iter().map(read).collect()
    });
    let content = read(file).expect("a signed recording can be opened");
    assert!(!(is_complete && content.is_damaged), "a complete recording is damaged");
    let is_proven = |frame: &&Frame| is_complete || frame.0 < result.proven_ns;
    let original = signed.iter().find(|signed| {
        let mut tracks = signed.frames.iter().zip(&content.frames);
        signed.header == content.header
            && tracks.all(|(signed, read)| signed.iter().filter(is_proven).eq(read.iter().filter(is_proven)))
    });
    let original = original.unwrap_or_else(|| {
        panic!(
            "nobody signed this, but the result is {:?} up to {} ns",
            result.result, result.proven_ns
        )
    });

    if is_complete {
        let mut reader = open(file).expect("it was opened before");
        reader.seek(seek_ns).expect("only the file can fail");
        let (frames, is_damaged) = read_frames(&mut reader);
        assert!(!is_damaged, "a complete recording is damaged");
        let mut tracks = original.frames.iter().zip(&frames);
        assert!(
            tracks.all(|(signed, read)| signed.ends_with(read)),
            "other frames after a seek to {seek_ns} ns"
        );
    }
    Some(result.result)
}

/// Checks the signatures of a damaged recording, and of its repaired copy, which keeps them.
pub(crate) fn signature(data: &[u8]) {
    let mut input = Input(data);
    let (is_repaired, seek_ns) = (input.byte() & 1 != 0, u64::from(input.byte()) * 100_000_000);
    let result = check(input.0, seek_ns);
    if is_repaired {
        let Ok(mut recovery) = Recovery::new(Cursor::new(input.0)) else {
            return;
        };
        let Ok((copy, _)) = recovery.repair(Cursor::new(Vec::new())) else {
            return;
        };
        let copied = check(copy.get_ref(), seek_ns);
        assert!(
            result != Some(SignatureResult::Complete) || copied == result,
            "the repaired copy is {copied:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seeds;

    #[test]
    fn valid_files_are_proven() {
        for (file, is_finished) in signed_recordings() {
            let expected = if is_finished {
                SignatureResult::Complete
            } else {
                SignatureResult::EndMissing
            };
            assert_eq!(check(&file, 7_000_000_000), Some(expected));
        }
        seeds::webm_signature().iter().for_each(|seed| signature(&seed.data));
    }
}
