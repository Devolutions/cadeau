//! Compares the readers and the writers of XMF with FFmpeg, which must be in the `PATH`. See `README.md`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[cfg(feature = "recorder")]
use cadeau as _;
use xmf_aes as _;
use xmf_color as _;
use xmf_container_check::{check_all, check_long, check_writers, ffprobe, mp4, save, webm, Failure};
use xmf_media as _;
use xmf_mp4 as _;
use xmf_sign as _;
use xmf_webm as _;

const USAGE: &str = "xmf-container-check FOLDER [FILTER]          makes the files in a folder, and compares them
xmf-container-check --show ffprobe|webm|mp4 FILE     shows what a file has
xmf-container-check --write FOLDER [FILTER]  writes and compares files from those of a folder; with the feature
                                             `recorder`, also makes recordings there first
xmf-container-check --long FOLDER [FILTER]   does the same with files that are long or larger than 4 GB
xmf-container-check --hours FOLDER [FILTER]  does the same with recordings of an hour, made with the feature `recorder`
xmf-container-check --save FOLDER                    makes the files of the test that needs no FFmpeg";

fn write_all(folder: &Path, filter: &str) -> Result<String, Failure> {
    std::fs::create_dir_all(folder)?;
    #[cfg(feature = "recorder")]
    xmf_container_check::record_all(folder)?;
    check_writers(folder, filter, 4)
}

/// Runs one file at a time, since the pictures take much memory.
fn write_hours(folder: &Path, filter: &str) -> Result<String, Failure> {
    std::fs::create_dir_all(folder)?;
    #[cfg(feature = "recorder")]
    xmf_container_check::record_long(folder, filter)?;
    check_writers(folder, filter, 1)
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["--show", "ffprobe", file] => ffprobe::read(file.as_ref()).map(|movie| movie.to_string()),
        ["--show", "webm", file] => webm::read(file.as_ref()).map(|movie| movie.to_string()),
        ["--show", "mp4", file] => mp4::read(file.as_ref()).map(|movie| movie.to_string()),
        ["--write", folder, ref filter @ ..] if filter.len() < 2 => {
            write_all(&PathBuf::from(folder), filter.first().copied().unwrap_or(""))
        }
        ["--long", folder, ref filter @ ..] if filter.len() < 2 => {
            check_long(&PathBuf::from(folder), filter.first().copied().unwrap_or(""))
        }
        ["--hours", folder, ref filter @ ..] if filter.len() < 2 => {
            write_hours(&PathBuf::from(folder), filter.first().copied().unwrap_or("hour"))
        }
        ["--save", folder] => {
            let output = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data");
            save(&PathBuf::from(folder), &output).map(|()| String::new())
        }
        [folder, ref filter @ ..] if filter.len() < 2 && !folder.starts_with('-') => {
            let filter = filter.first().copied().unwrap_or("");
            check_all(&PathBuf::from(folder), filter, 4)
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
