//! Reads the command line.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use crate::failure::Failure;
use crate::text::quoted;
use crate::units::parse_time;

/// Option of a command.
#[derive(Debug)]
pub(crate) struct Opt {
    /// Name with its dashes.
    pub(crate) name: &'static str,
    pub(crate) short: Option<&'static str>,
    pub(crate) has_value: bool,
    /// Whether it can be there several times.
    pub(crate) is_repeated: bool,
}

impl Opt {
    /// Option that is followed by its value.
    pub(crate) const fn value(name: &'static str) -> Self {
        Self {
            name,
            short: None,
            has_value: true,
            is_repeated: false,
        }
    }

    /// Same as [`value`](Self::value), but it can be there several times.
    pub(crate) const fn values(name: &'static str) -> Self {
        Self {
            is_repeated: true,
            ..Self::value(name)
        }
    }

    /// Option that is there or not.
    pub(crate) const fn flag(name: &'static str) -> Self {
        Self {
            name,
            short: None,
            has_value: false,
            is_repeated: false,
        }
    }
}

pub(crate) const OUTPUT: Opt = Opt {
    name: "--output",
    short: Some("-o"),
    has_value: true,
    is_repeated: false,
};
pub(crate) const FORCE: Opt = Opt::flag("--force");
pub(crate) const JSON: Opt = Opt::flag("--json");

/// All the commands have it.
const HELP: Opt = Opt {
    name: "--help",
    short: Some("-h"),
    has_value: false,
    is_repeated: false,
};

/// What follows the name of a command.
#[derive(Debug)]
pub(crate) struct Args {
    command: &'static str,
    files: Vec<PathBuf>,
    options: Vec<(&'static str, OsString)>,
}

impl Args {
    /// After `--`, there are only files.
    pub(crate) fn parse(
        command: &'static str,
        options: &'static [Opt],
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<Self, Failure> {
        let mut parsed = Self {
            command,
            files: Vec::new(),
            options: Vec::new(),
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                parsed.files.extend(args.map(PathBuf::from));
                break;
            }
            if arg == "-" || !arg.as_encoded_bytes().starts_with(b"-") {
                parsed.files.push(arg.into());
                continue;
            }
            // `--name=value` needs UTF-8, unlike `--name value`.
            let (name, value) = match arg.to_str().and_then(|arg| arg.split_once('=')) {
                Some((name, value)) if name.starts_with("--") => (OsStr::new(name), Some(OsString::from(value))),
                _ => (arg.as_os_str(), None),
            };
            let quoted_name = quoted(name.as_ref());
            let mut known = options.iter().chain([&HELP]);
            let option = known
                .find(|option| name == option.name || option.short.is_some_and(|short| name == short))
                .ok_or_else(|| parsed.usage(&format!("unknown option {quoted_name}")))?;
            let value = match (option.has_value, value) {
                (true, Some(value)) => value,
                (true, None) => args
                    .next()
                    .ok_or_else(|| parsed.usage(&format!("option {quoted_name} needs a value")))?,
                (false, None) => OsString::new(),
                (false, Some(_)) => return Err(parsed.usage(&format!("option {quoted_name} has no value"))),
            };
            if !option.is_repeated && parsed.has(option.name) {
                return Err(parsed.usage(&format!("option {quoted_name} is there twice")));
            }
            parsed.options.push((option.name, value));
        }
        Ok(parsed)
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.options.iter().any(|(option, _)| *option == name)
    }

    /// Returns the value of an option.
    pub(crate) fn value(&self, name: &str) -> Option<&OsStr> {
        let mut options = self.options.iter();
        let option = options.find(|(option, _)| *option == name);
        option.map(|(_, value)| value.as_os_str())
    }

    /// Returns the value of an option and removes it.
    pub(crate) fn take(&mut self, name: &str) -> Option<OsString> {
        let index = self.options.iter().position(|(option, _)| *option == name)?;
        Some(self.options.remove(index).1)
    }

    /// Returns the values of an option that can be there several times, and removes them.
    pub(crate) fn take_all(&mut self, name: &str) -> Vec<OsString> {
        std::iter::from_fn(|| self.take(name)).collect()
    }

    /// Returns the only file.
    pub(crate) fn take_file(&mut self) -> Result<PathBuf, Failure> {
        let mut files = self.files.drain(..);
        match (files.next(), files.next()) {
            (Some(file), None) => Ok(file),
            (None, _) => Err(Failure::usage(Some(self.command), "a file is needed")),
            (Some(_), Some(extra)) => {
                let message = format!("there is one file too many: {}", quoted(&extra));
                Err(Failure::usage(Some(self.command), &message))
            }
        }
    }

    /// Returns all the files.
    pub(crate) fn take_files(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.files)
    }

    /// Returns the time that an option gives, in nanoseconds.
    pub(crate) fn take_time(&mut self, name: &str) -> Result<Option<u64>, Failure> {
        let Some(text) = self.take(name) else {
            return Ok(None);
        };
        let time_ns = text.to_str().and_then(parse_time).ok_or_else(|| {
            let text = quoted(text.as_ref());
            self.usage(&format!("{text} is not a time such as 90, 1:30 or 1:02:03.5"))
        })?;
        Ok(Some(time_ns))
    }

    /// Returns the output, when the command always needs one.
    pub(crate) fn take_output(&mut self) -> Result<PathBuf, Failure> {
        let output = self.take(OUTPUT.name);
        let output = output.ok_or_else(|| self.usage("the output is needed, with \"-o\""))?;
        Ok(output.into())
    }

    /// Makes an error about this command line.
    pub(crate) fn usage(&self, message: &str) -> Failure {
        Failure::usage(Some(self.command), message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTIONS: &[Opt] = &[OUTPUT, JSON, Opt::values("--part")];

    fn parse(args: &[&str]) -> Result<Args, String> {
        Args::parse("test", OPTIONS, args.iter().map(OsString::from)).map_err(|failure| {
            assert_eq!(failure.exit_code(), 2);
            failure.to_string()
        })
    }

    #[test]
    fn options_can_be_anywhere() {
        for args in [
            &["a", "--json", "-o", "b"][..],
            &["--output=b", "a", "--json"],
            &["--json", "--output", "b", "--", "a"],
        ] {
            let mut args = parse(args).expect("the options are right");
            assert!(args.has("--json") && !args.has("--help"));
            assert_eq!(args.take_file().expect("there is one"), PathBuf::from("a"));
            assert_eq!(args.take_output().expect("there is one"), PathBuf::from("b"));
        }
        let mut args = parse(&["-o", "--json", "--", "-a"]).expect("the options are right");
        assert_eq!(args.take_output().expect("there is one"), PathBuf::from("--json"));
        assert_eq!(args.take_file().expect("there is one"), PathBuf::from("-a"));
        let mut args = parse(&["--part", "b", "--part=a"]).expect("the options are right");
        assert_eq!(args.take_all("--part"), ["b", "a"]);
        assert!(args.take_all("--part").is_empty());
        let mut args = parse(&["-"]).expect("this is a file");
        assert_eq!(args.take_file().expect("there is one"), PathBuf::from("-"));
    }

    #[test]
    fn wrong_options_are_errors() {
        let message = |args: &[&str]| parse(args).expect_err("the options are wrong");
        let see = "(see \"cadeau test --help\")";
        assert_eq!(message(&["--jsn"]), format!("unknown option \"--jsn\" {see}"));
        assert_eq!(message(&["-j\u{1B}"]), format!("unknown option \"-j\\u{{1b}}\" {see}"));
        assert_eq!(message(&["-o"]), format!("option \"-o\" needs a value {see}"));
        assert_eq!(message(&["--json=1"]), format!("option \"--json\" has no value {see}"));
        assert_eq!(
            message(&["-o", "a", "--output=b"]),
            format!("option \"--output\" is there twice {see}")
        );
        let mut args = parse(&["a", "b"]).expect("the options are right");
        assert!(args.take_file().is_err() && args.take_output().is_err());
        assert!(parse(&[]).expect("nothing is wrong yet").take_file().is_err());
    }
}
