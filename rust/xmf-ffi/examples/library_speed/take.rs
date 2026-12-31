//! A take: a process that measures the cases once, and writes the times for the main one.

use std::path::Path;
use std::process;

use crate::codecs::{Sound, Videos};
use crate::files::{self, TempDir};
use crate::measure::{self, Machine, Times};
use crate::pixels::{self, Buffers};
use crate::{library, Options};

/// The differences to report. Smaller ones are often noise: see `PORTING.md`.
const CODEC_LIMIT: f64 = 0.05;
const FILE_LIMIT: f64 = 0.10;
const PIXEL_LIMIT: f64 = 0.10;

/// Starts the line about the machine, instead of the name of a case.
const MACHINE: &str = "machine";

/// What a take tells about a case.
pub(crate) struct Row {
    pub(crate) name: String,
    /// See `Case`.
    pub(crate) limit: Option<f64>,
    /// `None` if a library cannot do it.
    pub(crate) times: Option<Times>,
}

/// Measures the cases, and writes a line for each one.
pub(crate) fn run(options: &Options, new: &Path) {
    // The main process removes it, because Windows cannot remove a library that is loaded.
    let folder = TempDir::new(process::id());
    // If the first side is always a little slower, for example because of its memory, the takes do not agree about it.
    let is_swapped = options.take % 2 == 0;
    let paths = [options.old.as_path(), new];
    let paths = if is_swapped { [paths[1], paths[0]] } else { paths };
    let sides = library::load_copies(paths, &folder);
    let (videos, sound) = (Videos::new(&folder), Sound::new(&folder));
    let webm_file = folder.path("input.webm");
    let mut buffers = [(64, 64), (1280, 720), (3840, 2160)].map(Buffers::new);
    let [small, large, largest] = &mut buffers;

    let mut cases = videos.cases(CODEC_LIMIT);
    cases.extend(sound.cases(CODEC_LIMIT));
    cases.extend(files::cases(&folder, &webm_file, FILE_LIMIT));
    // Small images take less than a microsecond, and the place of the code in the library changes this.
    cases.extend(pixels::cases(small, &sides[1], None));
    cases.extend(pixels::cases(large, &sides[1], Some(PIXEL_LIMIT)));
    cases.extend(pixels::cases(largest, &sides[1], Some(PIXEL_LIMIT)));
    cases.retain(|case| {
        let is_wanted = options.only.is_empty() || options.only.contains(&case.name);
        is_wanted && case.name.contains(&options.case)
    });

    let mut machine = Machine::default();
    for case in &cases {
        eprintln!("{}", case.name);
        let times = measure::time(case, &sides, options.duration, &mut machine);
        let limit = case.limit.unwrap_or(0.0);
        let values = times.map_or_else(String::new, |Times { mut times, mut written }| {
            if is_swapped {
                times.reverse();
                written.reverse();
            }
            format!("\t{}\t{}\t{}\t{}", times[0], times[1], written[0], written[1])
        });
        println!("{}\t{limit}{values}", case.name);
    }
    let [median, tenth] = machine.disturbance();
    println!("{MACHINE}\t{median}\t{tenth}");
}

/// Reads what [`run`] wrote. The last value is the one of [`Machine::disturbance`].
pub(crate) fn read(output: &str) -> Option<(Vec<Row>, [f64; 2])> {
    let mut rows = Vec::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields[..] {
            [MACHINE, median, tenth] => return Some((rows, [median.parse().ok()?, tenth.parse().ok()?])),
            [name, limit, ref values @ ..] => rows.push(Row {
                name: name.to_owned(),
                limit: Some(limit.parse().ok()?).filter(|limit| *limit > 0.0),
                times: match values {
                    [old, new, old_written, new_written] => Some(Times {
                        times: [old.parse().ok()?, new.parse().ok()?],
                        written: [old_written.parse().ok()?, new_written.parse().ok()?],
                    }),
                    _ => None,
                },
            }),
            _ => return None,
        }
    }
    None
}
