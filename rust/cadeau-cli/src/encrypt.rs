//! `cadeau encrypt` and `cadeau decrypt`

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use xmf_webm::{remux_file_changed, Encryption, Reader, RemuxOptions};

use crate::args::{Args, Opt, FORCE, OUTPUT};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::key::{key_id, parse_hex, to_hex, Key, KEY, STDIN};
use crate::new_file::{Existing, Output};
use crate::text::quoted;

const KEY_ID: Opt = Opt::value("--key-id");
const OLD_KEY: Opt = Opt::value("--old-key");

pub(crate) const ENCRYPT_OPTIONS: &[Opt] = &[KEY, KEY_ID, OLD_KEY, OUTPUT, FORCE];
pub(crate) const DECRYPT_OPTIONS: &[Opt] = &[KEY, OUTPUT, FORCE];

/// Same limit as in the C interface.
const MAX_ID_LEN: usize = 64;

pub(crate) fn encrypt(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let id = args.take(KEY_ID.name).map(|id| {
        let id = id.to_str().and_then(parse_hex);
        id.filter(|id| (1..=MAX_ID_LEN).contains(&id.len()))
            .ok_or_else(|| args.usage("the ID of a key is 2 to 128 hexadecimal digits, two for each byte"))
    });
    let id = id.transpose()?;
    if [KEY, OLD_KEY]
        .iter()
        .all(|option| args.value(option.name) == Some(STDIN.as_ref()))
    {
        return Err(args.usage("the standard input can only give one key"));
    }
    let key = Key::take_needed(&mut args)?;
    let old_key = Key::take(&mut args, &OLD_KEY)?;

    input::check_webm(&path, "encrypted")?;
    let old_id = read_key_id(&path)?;
    let old_key = match (old_id, old_key) {
        (Some(id), Some(key)) => Some((id, key)),
        (None, None) => None,
        (Some(_), None) => {
            let path = quoted(&path);
            return Err(Failure::Work(format!(
                "{path} is encrypted already: its key is needed, with \"--old-key\""
            )));
        }
        (None, Some(_)) => return Err(not_encrypted(&path)),
    };
    let no_random_number = || Failure::Work("the system gives no random number".to_owned());
    let id = match id {
        Some(id) => id,
        None => xmf_aes::random_key_id().ok_or_else(no_random_number)?.to_vec(),
    };
    let new_key = NewKey {
        encryption: Encryption::new(id.clone()),
        key: &key,
        first_iv: xmf_aes::random_iv().ok_or_else(no_random_number)?,
    };
    let existing = Existing::from_force(args.has(FORCE.name));
    let old_key = old_key.as_ref().map(|(id, key)| (id.as_slice(), key));
    change_key(&path, output, existing, old_key, Some(new_key))?;
    writeln!(stdout, "The ID of the key is {}", to_hex(&id)).map_err(Failure::Stdout)?;
    Ok(Outcome::Done)
}

pub(crate) fn decrypt(mut args: Args, _stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let output = args.take_output()?;
    let key = Key::take_needed(&mut args)?;
    input::check_webm(&path, "decrypted")?;
    let id = read_key_id(&path)?.ok_or_else(|| not_encrypted(&path))?;
    let existing = Existing::from_force(args.has(FORCE.name));
    change_key(&path, output, existing, Some((&id, &key)), None)?;
    Ok(Outcome::Done)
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
