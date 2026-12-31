//! `cadeau verify`

use std::fs::File;
use std::io::Write;

use xmf_webm::{check_signatures, SignatureResult};

use crate::args::{Args, Opt};
use crate::failure::{Failure, Outcome};
use crate::input;
use crate::key::{take_public_key, PUBLIC_KEY};
use crate::text::Time;

pub(crate) const OPTIONS: &[Opt] = &[PUBLIC_KEY];

pub(crate) fn run(mut args: Args, stdout: &mut dyn Write) -> Result<Outcome, Failure> {
    let path = args.take_file()?;
    let key = take_public_key(&mut args)?;
    input::check_webm(&path, "verified")?;
    let file = File::open(&path).map_err(|error| Failure::read(&path, &error))?;
    let check = check_signatures(file, &key).map_err(|error| Failure::read(&path, &error))?;
    let proven = Time(check.proven_ns);
    let (outcome, result) = match check.result {
        SignatureResult::Complete => (
            Outcome::Done,
            writeln!(
                stdout,
                "Complete and unchanged: all of it is signed with this key, up to its end at {proven}."
            ),
        ),
        SignatureResult::EndMissing if check.proven_ns == 0 => (
            Outcome::EndMissing,
            writeln!(stdout, "The end is missing, and nothing is proven."),
        ),
        SignatureResult::EndMissing => (
            Outcome::EndMissing,
            writeln!(
                stdout,
                "The end is missing. It is unchanged up to {proven}, and nothing is proven after that."
            ),
        ),
        SignatureResult::NotSigned => (
            Outcome::NotSigned,
            writeln!(
                stdout,
                "Not signed: nothing is proven. The signatures can also have been removed."
            ),
        ),
        // The library also gives a time here, but frames that were added later in the file can be before it.
        SignatureResult::Changed => (
            Outcome::Changed,
            writeln!(
                stdout,
                "Wrong: it was changed, is damaged, or is signed with another key. Nothing is proven."
            ),
        ),
    };
    result.map_err(Failure::Stdout)?;
    Ok(outcome)
}
