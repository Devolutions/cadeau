//! Finds what became slower between two builds of the native libraries.
//!
//! ```powershell
//! cargo run --release -p xmf-ffi --example library_speed -- <old> [<new>] [case=VP9] [seconds=1]
//! ```
//!
//! `<old>` and `<new>` are libraries, or folders with `xmf`, `xpp` or both. With only one, it is compared with a copy
//! of itself: every difference is then noise. `case` is a part of the names of the cases to measure, and `seconds` is
//! how long to measure each one in a take.
//!
//! The result is a table in Markdown. The exit code is 2 if something became slower.
//!
//! See "Speed checks" in `PORTING.md` for how it works, and how to build the libraries.

#![allow(unused_crate_dependencies)] // The dependencies of the library are visible here too.
#![allow(clippy::print_stdout, clippy::print_stderr)] // These are the result and the progress.

use core::fmt::Write as _;
use core::time::Duration;
use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

mod codecs;
mod files;
mod library;
mod measure;
#[allow(dead_code, unreachable_pub)] // `cadeau-wasm` uses the rest.
#[path = "../../../cadeau-wasm/src/pictures.rs"]
mod pictures;
mod pixels;
mod take;

use files::TempDir;
use measure::Times;
use take::Row;

/// A difference is only reported when so many takes agree.
const TAKES: usize = 3;

const SLOWER: u8 = 2;

struct Options {
    old: PathBuf,
    new: Option<PathBuf>,
    /// A part of the names of the cases.
    case: String,
    /// The names of the cases, or nothing for all.
    only: Vec<String>,
    duration: Duration,
    /// Which take this process is, or 0 for the main one.
    take: usize,
}

impl Options {
    fn read() -> Option<Self> {
        let (mut paths, mut case, mut only) = (Vec::new(), String::new(), Vec::new());
        let (mut duration, mut take) = (Duration::from_secs(1), 0);
        for argument in env::args().skip(1) {
            if let Some(part) = argument.strip_prefix("case=") {
                part.clone_into(&mut case);
            } else if let Some(name) = argument.strip_prefix("only=") {
                only.push(name.to_owned());
            } else if let Some(seconds) = argument.strip_prefix("seconds=") {
                duration = Duration::try_from_secs_f64(seconds.parse().ok()?).ok()?;
            } else if let Some(number) = argument.strip_prefix("take=") {
                take = number.parse().ok()?;
            } else {
                paths.push(PathBuf::from(argument));
            }
        }
        let mut paths = paths.into_iter();
        let options = Self {
            old: paths.next()?,
            new: paths.next(),
            case,
            only,
            duration,
            take,
        };
        paths.next().is_none().then_some(options)
    }

    /// Measures the cases in another process.
    ///
    /// The places of the code and of the memory change the times a little, and they stay the same as long as a process.
    /// So the takes of a single process could all agree on a difference that is only there.
    fn start_take(&self, take: usize, new: &Path, only: &[String]) -> (Vec<Row>, [f64; 2]) {
        let mut command = Command::new(env::current_exe().expect("the path of this program"));
        command.arg(format!("take={take}")).arg(&self.old).arg(new);
        command.arg(format!("seconds={}", self.duration.as_secs_f64()));
        command.arg(format!("case={}", self.case));
        command.args(only.iter().map(|name| format!("only={name}")));
        let child = command.stdout(Stdio::piped()).spawn().expect("start a take");
        let id = child.id();
        let output = child.wait_with_output().expect("wait for a take");
        TempDir::new(id).remove();
        assert!(output.status.success(), "a take failed: {}", output.status);
        take::read(&String::from_utf8_lossy(&output.stdout)).expect("the output of a take")
    }
}

/// A case, and its times in each take.
struct Case {
    name: String,
    limit: Option<f64>,
    takes: Vec<Times>,
}

/// What the takes tell about a case.
enum Verdict {
    /// A library cannot do it.
    Missing,
    Same,
    /// The smallest difference of all takes, so that it does not exaggerate.
    Slower(f64),
    Faster(f64),
}

impl Case {
    fn verdict(&self) -> Verdict {
        if self.takes.is_empty() {
            return Verdict::Missing;
        }
        let Some(limit) = self.limit else {
            return Verdict::Same;
        };
        let differences = || self.takes.iter().map(Times::difference);
        if differences().all(|difference| difference > limit) {
            Verdict::Slower(differences().fold(f64::INFINITY, f64::min))
        } else if differences().all(|difference| difference < -limit) {
            Verdict::Faster(-differences().fold(f64::NEG_INFINITY, f64::max))
        } else {
            Verdict::Same
        }
    }

    /// Writes a row of the table.
    fn row(&self) -> String {
        let Self { name, limit, takes } = self;
        let mut result = match self.verdict() {
            Verdict::Missing => return format!("| {name} | | | | | | not in both libraries |"),
            Verdict::Same if limit.is_none() => "not checked".to_owned(),
            Verdict::Same => String::new(),
            Verdict::Slower(difference) => format!("**slower by {:.0}%**", difference * 100.0),
            Verdict::Faster(difference) => format!("faster by {:.0}%", difference * 100.0),
        };
        // The encoder of VP8 chooses its settings from the clock, so a single take can differ without a reason.
        if takes.iter().all(|take| take.written[0] != take.written[1]) {
            let [old, new] = takes[0].written;
            let separator = if result.is_empty() { "" } else { ", " };
            _ = write!(result, "{separator}{old} bytes became {new}");
        }
        let best = |side: usize| takes.iter().map(|take| take.times[side]).fold(f64::INFINITY, f64::min);
        let mut row = format!("| {name} | {:.4} | {:.4} |", best(0), best(1));
        for index in 0..TAKES {
            let difference = takes.get(index).map(|take| take.difference() * 100.0);
            let difference = difference.map_or_else(String::new, |difference| format!("{difference:+.1}%"));
            _ = write!(row, " {difference} |");
        }
        format!("{row} {result} |")
    }
}

fn main() -> ExitCode {
    let Some(options) = Options::read() else {
        eprintln!("library_speed <old library or folder> [<new one>] [case=<part of a name>] [seconds=1]");
        return ExitCode::FAILURE;
    };
    let new = options.new.as_ref().unwrap_or(&options.old);
    if options.take > 0 {
        take::run(&options, new);
        return ExitCode::SUCCESS;
    }
    if let Some(new) = &options.new {
        library::check_differ(&options.old, new);
    }

    let mut cases: Vec<Case> = Vec::new();
    let mut disturbance = [0.0f64; 2];
    for take in 1..=TAKES {
        let mut only = Vec::new();
        if take == TAKES {
            let has_difference = |case: &&Case| matches!(case.verdict(), Verdict::Slower(_) | Verdict::Faster(_));
            only.extend(cases.iter().filter(has_difference).map(|case| case.name.clone()));
            if only.is_empty() {
                break;
            }
        }
        eprintln!("Take {take}");
        let (rows, take_disturbance) = options.start_take(take, new, &only);
        disturbance = [0, 1].map(|index| disturbance[index].max(take_disturbance[index]));
        for Row { name, limit, times } in rows {
            if let Some(case) = cases.iter_mut().find(|case| case.name == name) {
                case.takes.extend(times);
            } else {
                let takes = times.into_iter().collect();
                cases.push(Case { name, limit, takes });
            }
        }
    }

    let is_slower = |case: &&Case| matches!(case.verdict(), Verdict::Slower(_));
    let slower = cases.iter().filter(is_slower).count();
    println!("{slower} of {} cases are slower.\n", cases.len());
    println!("| Case | Old, ms | New, ms | Take 1 | Take 2 | Take 3 | Result |");
    println!("| --- | ---: | ---: | ---: | ---: | ---: | --- |");
    for case in &cases {
        println!("{}", case.row());
    }
    let [median, tenth] = disturbance.map(|part| part * 100.0);
    println!(
        "\nIn the worst take, a fixed piece of code took {median:.0}% more than its best time half of the time, and \
         {tenth:.0}% more a tenth of the time. A quiet machine has a few percent."
    );
    if slower > 0 {
        ExitCode::from(SLOWER)
    } else {
        ExitCode::SUCCESS
    }
}
