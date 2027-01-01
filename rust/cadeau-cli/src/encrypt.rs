//! `cadeau encrypt` and `cadeau decrypt`

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use xmf_media::Container;
use xmf_mp4::file::{copy_file_changed, CopyOptions, KeyId};
use xmf_webm::{remux_file_changed, Encryption, Reader, RemuxOptions};

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::key::{key_id, parse_hex, several_keys, to_hex, Key, KEY, STDIN};
use crate::new_file::{Existing, Output};
use crate::part::mp4_failure;
use crate::text::quoted;

const KEY_ID: Opt = Opt::value("--key-id");
const OLD_KEY: Opt = Opt::value("--old-key");
const SCHEME: Opt = Opt::value("--scheme");

pub(crate) const ENCRYPT_OPTIONS: &[Opt] = &[KEY, KEY_ID, OLD_KEY, SCHEME, OUTPUT, FORCE];
pub(crate) const DECRYPT_OPTIONS: &[Opt] = &[KEY, OUTPUT, FORCE];

/// Same limit as in the C interface.
const MAX_ID_LEN: usize = 64;

/// How MP4 files are encrypted.
#[derive(Debug, Clone, Copy)]
enum Scheme {
    Cenc,
    Cbcs,
}

pub(crate) fn encrypt(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let id = args.take(KEY_ID.name).map(|id| {
        let id = id.to_str().and_then(parse_hex);
        id.filter(|id| (1..=MAX_ID_LEN).contains(&id.len()))
            .ok_or_else(|| args.usage("the ID of a key is 2 to 128 hexadecimal digits, two for each byte"))
    });
    let id = id.transpose()?;
    let scheme = args.take(SCHEME.name).map(|scheme| match scheme.to_str() {
        Some("cenc") => Ok(Scheme::Cenc),
        Some("cbcs") => Ok(Scheme::Cbcs),
        _ => Err(args.usage("the scheme is \"cenc\" or \"cbcs\"")),
    });
    let scheme = scheme.transpose()?;
    if [KEY, OLD_KEY]
        .iter()
        .all(|option| args.value(option.name) == Some(STDIN.as_ref()))
    {
        return Err(args.usage("the standard input can only give one key"));
    }
    let key = Key::take_needed(&mut args)?;
    let old_key = Key::take(&mut args, &OLD_KEY)?;

    let existing = Existing::from_force(args.has(FORCE.name));
    if input::open(&path)?.1 == Container::Mp4 {
        let id = id.map(|id| {
            KeyId::try_from(id)
                .map_err(|_| args.usage("the ID of a key is 32 hexadecimal digits for an MP4 file, two for each byte"))
        });
        let id = id.transpose()?;
        let id = id.or_else(xmf_aes::random_key_id).ok_or_else(no_random_number)?;
        let old_key = match_old_key(&path, read_mp4_key_id(&path)?, old_key)?;
        let encryption = match scheme.unwrap_or(Scheme::Cenc) {
            Scheme::Cenc => xmf_aes::random_iv().map(|iv| xmf_mp4::file::Encryption::cenc(id, iv)),
            Scheme::Cbcs => xmf_aes::random_block().map(|iv| xmf_mp4::file::Encryption::cbcs(id, iv)),
        };
        let encryption = encryption.ok_or_else(no_random_number)?;
        change_mp4_key(&path, output, existing, old_key, Some((encryption, &key)))?;
        return writeln!(stdout, "The ID of the key is {}", to_hex(&id))
            .map(|()| Outcome::Done)
            .map_err(Failure::Stdout);
    }
    input::check_webm(&path, "encrypted")?;
    if scheme.is_some() {
        return Err(args.usage("\"--scheme\" is only for MP4 files"));
    }
    let old_key = match_old_key(&path, read_key_id(&path)?, old_key)?;
    let id = match id {
        Some(id) => id,
        None => xmf_aes::random_key_id().ok_or_else(no_random_number)?.to_vec(),
    };
    let new_key = NewKey {
        encryption: Encryption::new(id.clone()),
        key: &key,
        first_iv: xmf_aes::random_iv().ok_or_else(no_random_number)?,
    };
    let old_key = old_key.as_ref().map(|(id, key)| (id.as_slice(), key));
    change_key(&path, output, existing, old_key, Some(new_key))?;
    writeln!(stdout, "The ID of the key is {}", to_hex(&id)).map_err(Failure::Stdout)?;
    Ok(Outcome::Done)
}

pub(crate) fn decrypt(mut args: Args, _stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let key = Key::take_needed(&mut args)?;
    let existing = Existing::from_force(args.has(FORCE.name));
    if input::open(&path)?.1 == Container::Mp4 {
        let id = read_mp4_key_id(&path)?.ok_or_else(|| not_encrypted(&path))?;
        change_mp4_key(&path, output, existing, Some((id, key)), None)?;
        return Ok(Outcome::Done);
    }
    input::check_webm(&path, "decrypted")?;
    let id = read_key_id(&path)?.ok_or_else(|| not_encrypted(&path))?;
    change_key(&path, output, existing, Some((&id, &key)), None)?;
    Ok(Outcome::Done)
}

fn no_random_number() -> Failure {
    Failure::Work("the system gives no random number".to_owned())
}

/// Puts together the ID that a file has for its key, and the key of the command line. Fails if one of them is missing.
fn match_old_key<I>(path: &Path, id: Option<I>, key: Option<Key>) -> Result<Option<(I, Key)>, Failure> {
    match (id, key) {
        (Some(id), Some(key)) => Ok(Some((id, key))),
        (None, None) => Ok(None),
        (Some(_), None) => Err(Failure::Work(format!(
            "{} is encrypted already: its key is needed, with \"--old-key\"",
            quoted(path)
        ))),
        (None, Some(_)) => Err(not_encrypted(path)),
    }
}

/// Does the same as [`change_key`] for MP4 files.
fn change_mp4_key(
    path: &Path,
    output: PathBuf,
    existing: Existing,
    old_key: Option<(KeyId, Key)>,
    new_key: Option<(xmf_mp4::file::Encryption, &Key)>,
) -> Result<(), Failure> {
    let keys = [
        old_key.as_ref().map(|(_, key)| key),
        new_key.as_ref().map(|(_, key)| *key),
    ];
    let key_paths = keys.into_iter().flatten().filter_map(Key::path);
    let inputs: Vec<_> = [path].into_iter().chain(key_paths).collect();
    let output = Output::create(output, existing, &inputs)?;
    copy_file_changed(path, output.part(), &CopyOptions::default(), |movie| {
        if let Some((id, key)) = &old_key {
            movie.add_key(*id, key.cipher());
        }
        match new_key {
            Some((encryption, key)) => movie.encrypt(encryption, key.cipher()),
            None => movie.decrypt(),
        }
        Ok(())
    })
    .map_err(|error| mp4_failure(path, output.path(), &error))?;
    output.finish()
}

fn read_mp4_key_id(path: &Path) -> Result<Option<KeyId>, Failure> {
    let file = File::open(path).map_err(|error| Failure::read(path, &error))?;
    let reader = xmf_mp4::file::Reader::new(file).map_err(|error| Failure::read(path, &error))?;
    match reader.key_ids()[..] {
        [] => Ok(None),
        [id] => Ok(Some(id)),
        _ => Err(several_keys(path)),
    }
}

struct NewKey<'a> {
    encryption: Encryption,
    key: &'a Key,
    first_iv: u64,
}

/// Copies a recording with another key. The old one has its ID.
fn change_key(
    path: &Path,
    output: PathBuf,
    existing: Existing,
    old_key: Option<(&[u8], &Key)>,
    new_key: Option<NewKey<'_>>,
) -> Result<(), Failure> {
    let keys = [old_key.map(|(_, key)| key), new_key.as_ref().map(|new_key| new_key.key)];
    let inputs: Vec<_> = [path]
        .into_iter()
        .chain(keys.into_iter().flatten().filter_map(Key::path))
        .collect();
    let output = Output::create(output, existing, &inputs)?;
    input::tell_lost_signatures(path);
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    options.cues_first = true;
    remux_file_changed(path, output.part(), options, |recording| {
        if let Some((id, key)) = old_key {
            recording.add_cipher(id, key.cipher());
        }
        if let Some(new_key) = new_key {
            recording.encrypt(new_key.encryption, new_key.key.cipher(), new_key.first_iv);
        }
        Ok(())
    })
    .map_err(|error| Failure::copy(path, output.path(), &error))?;
    output.finish()
}

fn read_key_id(path: &Path) -> Result<Option<Vec<u8>>, Failure> {
    let file = File::open(path).map_err(|error| Failure::read(path, &error))?;
    let reader = Reader::new(file).map_err(|error| Failure::read(path, &error))?;
    key_id(path, reader.header())
}

fn not_encrypted(path: &Path) -> Failure {
    Failure::Work(format!("{} is not encrypted", quoted(path)))
}
