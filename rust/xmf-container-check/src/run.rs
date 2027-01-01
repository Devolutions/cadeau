//! Makes the files and tests them.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

use crate::cases::{self, Case};
use crate::script::{SMALL, SMALL_SECRET};
use crate::{compare, compare_cut, compare_join, ffprobe, mp4, webm, Difference, Failure, Movie};

/// Where the copy of a part starts and ends, in nanoseconds.
const CUT: (u64, u64) = (1_200_000_000, 2_200_000_000);

/// What one step gave for a file.
#[derive(Debug)]
pub(crate) struct Finding {
    pub(crate) file: String,
    pub(crate) weight: u8,
    /// `read`, `copy` and so on.
    pub(crate) step: &'static str,
    pub(crate) difference: Difference,
}

/// Results of all the files.
#[derive(Debug, Default)]
pub(crate) struct Results {
    pub(crate) findings: Vec<Finding>,
    /// Files that FFmpeg could not make, with its message.
    pub(crate) not_made: Vec<(String, String)>,
    pub(crate) file_count: usize,
    /// Files without any difference.
    pub(crate) good_count: usize,
}

fn ffmpeg(folder: &Path, args: &[&str]) -> Result<String, Failure> {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostdin", "-v", "error", "-y"])
        .args(args)
        .current_dir(folder)
        .output()?;
    let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if output.status.success() {
        Ok(message)
    } else {
        Err(message.into())
    }
}

/// Makes the files that the cases take.
pub(crate) fn make_inputs(folder: &Path) -> Result<(), Failure> {
    let text =
        "1\n00:00:00,500 --> 00:00:01,500\nHello <i>one</i>\n\n2\n00:00:02,000 --> 00:00:02,800\nTwo\nlines é漢\n";
    fs::write(folder.join("text.srt"), text)?;
    fs::write(folder.join("text2.srt"), text.replace("Hello", "Bonjour"))?;
    let chapter = |start: u32, end: u32, title: &str| {
        format!("[CHAPTER]\nTIMEBASE=1/1000\nSTART={start}\nEND={end}\ntitle={title}\n")
    };
    let chapters = [
        chapter(0, 1000, "Start"),
        chapter(1000, 2500, "Été 漢"),
        chapter(2500, 3000, "End"),
    ];
    fs::write(
        folder.join("chapters.txt"),
        format!(";FFMETADATA1\n{}", chapters.concat()),
    )?;
    let font: Vec<u8> = (0..1000u32).map(|index| (index * 7).to_le_bytes()[0]).collect();
    fs::write(folder.join("font.ttf"), font)?;
    ffmpeg(
        folder,
        &["-f", "lavfi", "-i", "testsrc=s=32x32", "-frames:v", "1", "cover.png"],
    )?;
    make(folder, &cases::hdr_source())?;
    Ok(())
}

pub(crate) fn make(folder: &Path, case: &Case) -> Result<PathBuf, Failure> {
    let path = folder.join(&case.name);
    if !path.exists() {
        let mut args: Vec<&str> = case.args.iter().map(String::as_str).collect();
        // Rotation is an option of the input.
        if let Some(index) = args.iter().position(|arg| arg.starts_with("-display_rotation")) {
            let rotation: Vec<&str> = args.drain(index..index + 2).collect();
            args.splice(0..0, rotation);
        }
        args.push(&case.name);
        if let Err(error) = ffmpeg(folder, &args) {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        if case.kept < 100 {
            let content = fs::read(&path)?;
            fs::write(&path, &content[..content.len() * case.kept / 100])?;
        }
        if let Some((name, other)) = case.renamed {
            let mut content = fs::read(&path)?;
            let found = content.windows(name.len()).position(|window| window == name.as_bytes());
            let start = found.ok_or("the name to replace is missing")?;
            content[start..start + name.len()].copy_from_slice(other.as_bytes());
            fs::write(&path, &content)?;
        }
    }
    Ok(path)
}

/// Decodes the pictures and the sound. Returns the messages, and a checksum of each track.
fn decode(folder: &Path, name: &str) -> (String, String) {
    let args = ["-i", name, "-map", "0:v?", "-map", "0:a?", "-fps_mode", "passthrough"];
    let args = [&args[..], &["-f", "streamhash", "-hash", "adler32", "-"]].concat();
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostdin", "-v", "error"])
        .args(args)
        .current_dir(folder)
        .output();
    let Ok(output) = output else {
        return ("FFmpeg cannot start".to_owned(), String::new());
    };
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    let hashes = text(&output.stdout);
    let hashes: Vec<&str> = hashes.lines().filter(|line| !line.starts_with('#')).collect();
    (text(&output.stderr), hashes.join(" "))
}

/// Removes the numbers and the addresses, so that the same problem has the same message in all files.
pub(crate) fn general(message: &str) -> String {
    let line = message.lines().next().unwrap_or("");
    let line = line.rsplit_once("] ").map_or(line, |(_, line)| line);
    line.chars()
        .filter(|character| !character.is_ascii_digit())
        .take(90)
        .collect()
}

pub(crate) fn failure(what: &str, error: &dyn std::error::Error) -> Difference {
    let mut detail = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        detail = format!("{detail}: {error}");
        source = error.source();
    }
    Difference {
        what: format!("{what}: {}", general(&detail)),
        codec: String::new(),
        detail,
    }
}

/// What a step does with a file.
type Step<'a> = (&'static str, Box<dyn Fn(&Path) -> Result<(), Failure> + 'a>);

/// Whether a difference in a copy of an MP4 file is right. What is decoded is compared too.
pub(crate) fn is_expected(step: &str, difference: &Difference) -> bool {
    // Our reader puts the parameter sets of H.264 in front of the key frames, and our writer takes the header of AV1 from the
    // frames, where some encoders have another one.
    let what = (difference.codec.as_str(), difference.what.as_str());
    matches!(what, ("h264", "content") | ("av1", "private data")) && matches!(step, "copy" | "live")
}

type Copy = fn(&Path, &Path) -> Result<(), Failure>;

type Cut = fn(&Path, &Path, u64, u64) -> Result<(), Failure>;

/// Leaves out what the reader does not give, since each step would tell it again.
fn without_lost_tracks(mut movie: Movie, read: &Movie) -> Movie {
    let mut others = read.tracks.clone();
    movie.tracks.retain(|track| {
        let is_same = |other: &crate::Track| {
            other.kind == track.kind && (other.codec == track.codec || other.codec.starts_with('?'))
        };
        let found = others.iter().position(is_same);
        found.map(|index| others.remove(index)).is_some()
    });
    movie
}

fn test(folder: &Path, case: &Case) -> Result<Vec<(&'static str, Difference)>, Failure> {
    let path = make(folder, case)?;
    let mut expected = ffprobe::read(&path)?;
    let is_matroska = matches!(
        path.extension().and_then(|text| text.to_str()),
        Some("mkv" | "mka" | "mks" | "webm")
    );
    let mut found = Vec::new();
    let read = if is_matroska {
        webm::read(&path)
    } else {
        mp4::read(&path)
    };
    let read = match read {
        Ok(read) => read,
        Err(error) => {
            found.push(("read", failure("error", &*error)));
            return Ok(found);
        }
    };
    if case.kept < 100 {
        // FFmpeg also gives the last packet, which is not complete, and the duration that the whole file had.
        expected.duration_ns = None;
        for track in &mut expected.tracks {
            let len = track.packets.len();
            let is_same = |other: &&crate::Track| other.kind == track.kind && other.packets.len() + 1 == len;
            if read.tracks.iter().any(|other| is_same(&other)) {
                track.packets.pop();
            }
        }
    }
    let differences = compare(&expected, &read, false);
    found.extend(differences.into_iter().map(|difference| ("read", difference)));
    if read.tracks.is_empty() {
        return Ok(found);
    }
    let track_count = expected.tracks.len();
    let mut expected = without_lost_tracks(expected, &read);
    let has_all_tracks = expected.tracks.len() == track_count;
    if !has_all_tracks {
        expected.duration_ns = None;
    }
    // Some files do not start at zero.
    let first = expected
        .tracks
        .iter()
        .filter_map(|track| track.packets.first())
        .map(|packet| packet.time_ns);
    let start = u64::try_from(first.max().unwrap_or(0) / 1_000_000_000 * 1_000_000_000)?;
    let part = (start + CUT.0, start + CUT.1);
    let (messages, hashes) = decode(folder, &case.name);

    let copies: [(&'static str, Copy); 2] = if is_matroska {
        [("copy", webm::copy), ("remux", webm::remux)]
    } else {
        [("copy", mp4::copy), ("remux", mp4::remux)]
    };
    let mut steps: Vec<Step<'_>> = Vec::new();
    for (name, function) in copies {
        if name == "copy" && !is_matroska && !mp4::is_recording(&expected) {
            continue;
        }
        let input = path.clone();
        steps.push((name, Box::new(move |output| function(&input, output))));
    }
    let (cut, join) = if is_matroska {
        (webm::cut as Cut, webm::join as Copy)
    } else {
        (mp4::cut as Cut, mp4::join as Copy)
    };
    let input = path.clone();
    steps.push(("cut", Box::new(move |output| cut(&input, output, part.0, part.1))));
    let input = path.clone();
    steps.push(("join", Box::new(move |output| join(&input, output))));
    for (step, function) in steps {
        let name = format!("{step}-{}", case.name);
        let output = folder.join("out").join(&name);
        if let Err(error) = function(&output) {
            found.push((step, failure("error", &*error)));
            continue;
        }
        let actual = match ffprobe::read(&output) {
            Ok(actual) => actual,
            Err(error) => {
                found.push((step, failure("FFmpeg cannot read it", &*error)));
                continue;
            }
        };
        let mut differences = match step {
            "cut" => compare_cut(&expected, &actual, part.0.try_into()?, part.1.try_into()?),
            "join" => compare_join(&expected, &actual),
            _ => compare(&expected, &actual, true),
        };
        if !is_matroska {
            differences.retain(|difference| !is_expected(step, difference));
        }
        let is_same = differences.is_empty() && has_all_tracks;
        found.extend(differences.into_iter().map(|difference| (step, difference)));
        let (other_messages, other_hashes) = decode(folder, &format!("out/{name}"));
        // The header of TTA has the number of samples, so FFmpeg does not expect a part of it.
        let is_wrong_tta = matches!(step, "cut" | "join") && case.name.contains("tta");
        if messages.is_empty() && !other_messages.is_empty() && !is_wrong_tta {
            found.push((
                step,
                Difference {
                    what: format!("FFmpeg cannot decode it: {}", general(&other_messages)),
                    codec: String::new(),
                    detail: other_messages,
                },
            ));
        } else if is_same && matches!(step, "copy" | "remux") && hashes != other_hashes {
            found.push((
                step,
                Difference {
                    what: "decoded pictures or sound".to_owned(),
                    codec: String::new(),
                    detail: format!("{hashes} became {other_hashes}"),
                },
            ));
        }
    }
    Ok(found)
}

/// Tests all the cases in a folder. The files that are already there are not made again.
///
/// # Errors
///
/// Fails when FFmpeg cannot be started, or when the folder cannot be used.
pub(crate) fn run(folder: &Path, cases: &[Case], jobs: usize) -> Result<Results, Failure> {
    fs::create_dir_all(folder.join("out"))?;
    make_inputs(folder)?;
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Results::default());
    thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let result = test(folder, case);
                    let mut results = results.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    results.file_count += 1;
                    match result {
                        Ok(found) => {
                            results.good_count += usize::from(found.is_empty());
                            results
                                .findings
                                .extend(found.into_iter().map(|(step, difference)| Finding {
                                    file: case.name.clone(),
                                    weight: case.weight,
                                    step,
                                    difference,
                                }));
                        }
                        Err(error) => results.not_made.push((case.name.clone(), error.to_string())),
                    }
                }
            });
        }
    });
    Ok(results.into_inner()?)
}

/// Tests the reader and the copies of a file without FFmpeg. `expected` is what `ffprobe` found in it.
///
/// Each line of the result has a step, a difference and a codec.
///
/// # Errors
///
/// Fails when the copies cannot be written in `folder`.
pub fn check_saved(path: &Path, expected: &Movie, folder: &Path) -> Result<Vec<String>, Failure> {
    let is_matroska = !matches!(path.extension().and_then(|text| text.to_str()), Some("mp4" | "mov"));
    type Read = fn(&Path) -> Result<Movie, Failure>;
    let (read, copies): (Read, [(&str, Copy); 2]) = if is_matroska {
        (webm::read, [("copy", webm::copy), ("remux", webm::remux)])
    } else {
        (mp4::read, [("copy", mp4::copy), ("remux", mp4::remux)])
    };
    let line = |step: &str, difference: &Difference| {
        format!("{step}\t{}\t{}", difference.what, difference.codec)
            .trim_end()
            .to_owned()
    };
    let movie = match read(path) {
        Ok(movie) => movie,
        Err(error) => return Ok(vec![line("read", &failure("error", &*error))]),
    };
    let mut lines: Vec<String> = compare(expected, &movie, false)
        .iter()
        .map(|found| line("read", found))
        .collect();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    for (step, copy) in copies {
        let output = folder.join(format!("{step}-{name}"));
        match copy(path, &output).and_then(|()| read(&output)) {
            Ok(result) => {
                let mut differences = compare(&movie, &result, false);
                differences.retain(|difference| is_matroska || !is_expected(step, difference));
                lines.extend(differences.iter().map(|found| line(step, found)));
            }
            Err(error) => lines.push(line(step, &failure("error", &*error))),
        }
    }
    Ok(lines)
}

/// Makes the files of the test that needs no FFmpeg, and what `ffprobe` finds in them. The small recordings of the folder are copied too.
///
/// # Errors
///
/// Fails when FFmpeg cannot make them, or when a folder cannot be used.
pub fn save(folder: &Path, output: &Path) -> Result<(), Failure> {
    fs::create_dir_all(folder)?;
    fs::create_dir_all(output)?;
    make_inputs(folder)?;
    let recordings = output.join("recordings");
    fs::create_dir_all(&recordings)?;
    let names = ["vp8", "vp9", "av1", "h264"].map(|codec| format!("{codec}-{SMALL}"));
    for name in names.into_iter().chain([format!("vp9-{SMALL_SECRET}")]) {
        let (extension, saved) = if name.starts_with("h264") {
            ("mp4", ".mp4")
        } else {
            ("webm", "-webm.mkv")
        };
        let path = folder.join(format!("{name}.{extension}"));
        if path.exists() {
            fs::copy(&path, recordings.join(format!("{name}{saved}")))?;
        }
    }
    for case in cases::small() {
        let path = folder.join(&case.name);
        if path.exists() {
            fs::remove_file(&path)?;
        }
        make(folder, &case)?;
        fs::copy(&path, output.join(&case.name))?;
        fs::write(
            output.join(format!("{}.txt", case.name)),
            ffprobe::read(&path)?.to_string(),
        )?;
    }
    Ok(())
}
