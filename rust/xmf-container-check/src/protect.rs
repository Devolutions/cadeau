//! Encrypted and signed files: the keys of the tests, and what only these files need.

use std::fs;
use std::io::{BufReader, Cursor, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use xmf_aes::Aes128;
use xmf_sign::{SigningKey, VerifyingKey};
use xmf_webm::{check_signatures, Encryption, ParseError, Recording, RemuxOptions, SegmentHeader, SignatureResult};

use crate::compare::{compare, Difference};
use crate::movie::{Data, Kind, Movie, Packet};
use crate::write::difference;
use crate::{webm, Failure};

/// IDs and keys. They are only for tests, and protect nothing.
pub(crate) const KEYS: [(&[u8], [u8; 16]); 2] = [
    (b"first key of the tests", *b"not a secret no1"),
    (b"second key of the tests", *b"not a secret no2"),
];

/// Private key that signs the recordings of the tests.
pub(crate) const SIGNING_KEY: [u8; 32] = [7; 32];

/// Name of the track of the signatures.
const SIGNATURES: &str = "Cadeau signatures";

/// What is before the content of each encrypted frame: flags and a counter.
const FRAME_HEADER: usize = 9;

/// Returns the key with this ID.
pub(crate) fn cipher(id: &[u8]) -> Option<Aes128> {
    let (_, key) = KEYS.iter().find(|(other, _)| *other == id)?;
    Some(Aes128::new(key))
}

pub(crate) fn signer() -> Result<SigningKey, Failure> {
    Ok(SigningKey::new(&SIGNING_KEY).ok_or("the private key is refused")?)
}

/// Returns the ID of the key of a file. All the tracks have the same one.
pub(crate) fn key_id(header: &SegmentHeader) -> Option<Vec<u8>> {
    let encryption = header.tracks.iter().find_map(|track| track.encryption.as_ref())?;
    Some(encryption.key_id.clone())
}

/// Returns the ID of the key of a file. MP4 files have none.
pub(crate) fn key_id_of(path: &Path) -> Result<Option<Vec<u8>>, Failure> {
    if path.extension().is_some_and(|extension| extension == "mp4") {
        return Ok(None);
    }
    Ok(key_id(webm::open_locked(path)?.header()))
}

pub(crate) fn is_signed(path: &Path) -> Result<bool, Failure> {
    if path.extension().is_some_and(|extension| extension == "mp4") {
        return Ok(false);
    }
    let reader = webm::open_locked(path)?;
    let last = reader.header().tracks.last();
    Ok(last.is_some_and(xmf_webm::Track::is_signatures))
}

/// Removes the track of the signatures, which copies do not have.
pub(crate) fn remove_signatures(movie: &mut Movie) {
    let is_kept = |track: &crate::Track| track.properties.get("title").map(String::as_str) != Some(SIGNATURES);
    movie.tracks.retain(is_kept);
}

/// Copies a file with the key at `new` in [`KEYS`], or without any key.
pub(crate) fn change_key(input: &Path, output: &Path, new: Option<usize>) -> Result<(), Failure> {
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    let mut remuxer = Recording::parse_with(BufReader::new(fs::File::open(input)?), options)?;
    if let Some(id) = key_id(remuxer.header()) {
        remuxer.add_cipher(&id, cipher(&id).ok_or("unknown key")?);
    }
    if let Some((id, key)) = new.map(|new| KEYS[new]) {
        remuxer.encrypt(Encryption::new(id), Aes128::new(&key), u64::MAX - 20);
    }
    remuxer.remux(webm::create(output)?)?.flush()?;
    Ok(())
}

/// Compares what FFmpeg finds in an encrypted file, which it cannot decrypt, with what our reader finds with the key.
pub(crate) fn compare_encrypted(theirs: &Movie, ours: &Movie, id: &[u8]) -> Vec<Difference> {
    let mut found = Vec::new();
    let (mut theirs, mut ours) = (theirs.clone(), ours.clone());
    for (track, other) in theirs.tracks.iter_mut().zip(&mut ours.tracks) {
        // FFmpeg gives the ID in base 64.
        let is_secret = track.tags.remove("ENC_KEY_ID").is_some();
        let is_signatures = track.properties.get("title").map(String::as_str) == Some(SIGNATURES);
        if is_secret == is_signatures {
            found.push(difference("track with a key", format!("{:?} {is_secret}", track.kind)));
        }
        if track.kind != Some(Kind::Text) {
            let size = |packet: &Packet| packet.data.size;
            let sizes = track.packets.iter().zip(&other.packets);
            if let Some((a, b)) = sizes
                .map(|(a, b)| (size(a), size(b)))
                .find(|(a, b)| *a != b + FRAME_HEADER)
            {
                found.push(difference("size of an encrypted frame", format!("{a} for {b}")));
            }
        }
        for packet in track.packets.iter_mut().chain(&mut other.packets) {
            packet.data = Data::default();
        }
    }
    found.extend(compare(&theirs, &ours, false));
    if id.is_empty() {
        found.push(difference("ID of the key", "it is empty"));
    }
    found
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn split_at(data: &[u8], len: usize) -> Option<(&[u8], &[u8])> {
    (len <= data.len()).then(|| data.split_at(len))
}

/// Decrypts the first frames of a track with FFmpeg and OpenSSL, and compares them with ours.
pub(crate) fn compare_with_openssl(
    path: &Path,
    theirs: &Movie,
    ours: &Movie,
    id: &[u8],
) -> Result<Vec<Difference>, Failure> {
    const COUNT: usize = 2;
    let (_, key) = KEYS.iter().find(|(other, _)| *other == id).ok_or("unknown key")?;
    let mut found = Vec::new();
    for (index, (track, other)) in theirs.tracks.iter().zip(&ours.tracks).enumerate() {
        let letter = match track.kind {
            Some(Kind::Video) => 'v',
            Some(Kind::Audio) => 'a',
            _ => continue,
        };
        let output = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-copyts", "-fflags", "+noparse", "-i"])
            .arg(path)
            .args(["-map", &format!("0:{index}"), "-c", "copy", "-copyinkf"])
            .args([&format!("-frames:{letter}"), &COUNT.to_string(), "-f", "data", "-"])
            .output()?;
        let mut data = output.stdout.as_slice();
        for (packet, ours) in track.packets.iter().zip(&other.packets).take(COUNT) {
            let (frame, rest) = split_at(data, packet.data.size).ok_or("FFmpeg gives too little")?;
            data = rest;
            let (Some((header, content)), Some(1)) = (split_at(frame, FRAME_HEADER), frame.first()) else {
                found.push(difference("frame that is not encrypted", format!("track {index}")));
                continue;
            };
            let mut child = Command::new("openssl")
                .args(["enc", "-d", "-aes-128-ctr", "-K", &hex(key), "-iv"])
                .arg(format!("{}{:016}", hex(&header[1..]), 0))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let content = content.to_vec();
            let mut input = child.stdin.take().ok_or("no input")?;
            // Both programs would wait for each other if the output was not read at the same time.
            let writer = std::thread::spawn(move || input.write_all(&content));
            let plain = child.wait_with_output()?.stdout;
            writer.join().map_err(|_| "the thread stopped")??;
            if Data::new(&plain) != ours.data {
                let detail = format!("{} became {}", Data::new(&plain), ours.data);
                found.push(difference("frame that OpenSSL decrypts", detail));
            }
        }
    }
    Ok(found)
}

/// Checks that an encrypted file cannot be read without its key, nor with another one.
pub(crate) fn check_refusal(path: &Path) -> Result<Vec<Difference>, Failure> {
    let mut found = Vec::new();
    let result = webm::open_locked(path)?.next_frame().map(|_| ());
    if !matches!(result, Err(ParseError::Encoded { .. })) {
        found.push(difference("read without a key", format!("{result:?}")));
    }
    let mut reader = webm::open_locked(path)?;
    let id = key_id(reader.header()).ok_or("there is no key")?;
    reader.add_cipher(&id, Aes128::new(&[0; 16]));
    let first = reader.header().tracks.iter().position(xmf_webm::Track::is_video);
    for _ in 0..50 {
        match reader.next_frame() {
            Err(ParseError::WrongKey { .. }) | Ok(None) => {}
            Ok(Some(packet)) if Some(usize::from(packet.frame.track.get()) - 1) != first => {}
            other => {
                found.push(difference("read with a wrong key", format!("{:?}", other.map(|_| ()))));
                break;
            }
        }
    }
    Ok(found)
}

/// Checks the signatures of a file that a step made from a signed one.
pub(crate) fn check_signature(path: &Path, step: &str, duration_ns: Option<i64>) -> Result<Vec<Difference>, Failure> {
    if path.extension().is_some_and(|extension| extension == "mp4") {
        return Ok(Vec::new());
    }
    let verifier = VerifyingKey::new(signer()?.public_key());
    let check = check_signatures(BufReader::new(fs::File::open(path)?), &verifier)?;
    let result = check.result;
    let proven_ns = i64::try_from(check.proven_ns)?;
    let is_right = match step {
        "source" | "copy" | "live" => {
            let duration_ns = duration_ns.unwrap_or(proven_ns);
            result == SignatureResult::Complete && (proven_ns - duration_ns).abs() <= 1_000_000
        }
        // The end is missing, or something is damaged.
        "repair-end" | "repair-start" | "repair-middle" => result != SignatureResult::Complete,
        _ => result == SignatureResult::NotSigned,
    };
    Ok(if is_right {
        Vec::new()
    } else {
        vec![difference(
            "signatures",
            format!("{result:?} until {proven_ns} ns, of {duration_ns:?}"),
        )]
    })
}

/// Changes one byte at many places of a signed file. Where the signatures are still right, the content must be the same.
pub(crate) fn check_changes(path: &Path, output: &Path, has_ffmpeg: bool) -> Result<Vec<Difference>, Failure> {
    let read = |path: &Path| {
        let mut movie = if has_ffmpeg {
            crate::ffprobe::read(path)?
        } else {
            webm::read(path)?
        };
        // These are not signed.
        movie.duration_ns = None;
        Ok::<_, Failure>(movie)
    };
    let verifier = VerifyingKey::new(signer()?.public_key());
    let original = fs::read(path)?;
    let expected = read(path)?;
    let mut found = Vec::new();
    // A long one takes more time.
    let count = if original.len() > 1_000_000 { 60 } else { 300 };
    for number in 0..count {
        // Half of them are in the header, where most of the elements are.
        let position = if number % 2 == 0 {
            number * 4
        } else {
            original.len() / count * number
        };
        let mut content = original.clone();
        let Some(byte) = content.get_mut(position) else {
            continue;
        };
        *byte ^= 0x15;
        let is_right = check_signatures(Cursor::new(&content), &verifier)
            .is_ok_and(|check| check.result == SignatureResult::Complete);
        if !is_right {
            continue;
        }
        fs::write(output, &content)?;
        let differences = match read(output) {
            Ok(movie) => compare(&expected, &movie, true),
            Err(error) => vec![crate::run::failure("error", &*error)],
        };
        if let Some(first) = differences.first() {
            let what = format!("a change is not found: {}", first.what);
            found.push(Difference {
                what,
                codec: first.codec.clone(),
                detail: format!("byte {position}: {}", first.detail),
            });
        }
    }
    Ok(found)
}
