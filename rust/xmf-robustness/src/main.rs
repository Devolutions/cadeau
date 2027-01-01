//! Runs the targets. See `README.md`.

mod memory;

use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use std::{env, fs, process, thread};

use xmf_av1 as _;
use xmf_bitstream as _;
use xmf_color as _;
use xmf_desktop as _;
use xmf_h264 as _;
use xmf_image as _;
use xmf_media as _;
use xmf_mp4 as _;
use xmf_opus as _;
use xmf_robustness::{Target, TARGETS};
use xmf_vorbis as _;
use xmf_vp8 as _;
use xmf_vp9 as _;
use xmf_webm as _;

const USAGE: &str = "\
xmf-robustness [--seconds N] [--seed SEED] [--jobs N] [TARGET...]   tests random inputs, of all the targets by default
xmf-robustness --seed SEED --number N [--save FILE] TARGET          tests one of them again
xmf-robustness --file FILE TARGET                                   tests the content of a file
xmf-robustness --export FOLDER                                      writes the valid inputs from which the others are made

A seed is a number, or any text such as the name of a commit.";

/// Longest time for one input. A slow computer that also does something else must not reach it.
const MAX_TIME: Duration = Duration::from_secs(60);

/// Largest allocation. The limits of the targets are far below.
const MAX_ALLOCATION: usize = 256 << 20;

/// Memory of all the inputs that run at the same time.
const MAX_MEMORY: usize = 1 << 30;

/// Time that a job gives to a target before the next one, so that they all get the same.
const TURN: Duration = Duration::from_millis(50);

#[derive(Debug)]
struct Options {
    seconds: u64,
    seed: u64,
    jobs: usize,
    number: Option<u64>,
    file: Option<String>,
    save: Option<String>,
    export: Option<String>,
    targets: Vec<&'static Target>,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut options = Self {
            seconds: 60,
            seed: 0,
            jobs: thread::available_parallelism().map_or(1, usize::from),
            number: None,
            file: None,
            save: None,
            export: None,
            targets: Vec::new(),
        };
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
            let number = |value: String| value.parse::<u64>().map_err(|error| format!("{value}: {error}"));
            match arg.as_str() {
                "--seconds" => options.seconds = number(value()?)?,
                "--seed" => options.seed = to_seed(&value()?),
                "--jobs" => options.jobs = usize::try_from(number(value()?)?).unwrap_or(1).max(1),
                "--number" => options.number = Some(number(value()?)?),
                "--file" => options.file = Some(value()?),
                "--save" => options.save = Some(value()?),
                "--export" => options.export = Some(value()?),
                name => options
                    .targets
                    .push(Target::find(name).ok_or_else(|| format!("{name}: no such target"))?),
            }
        }
        if options.targets.is_empty() {
            options.targets = TARGETS.iter().collect();
        }
        Ok(options)
    }
}

/// Reads a number, or makes one from the text (FNV-1a).
fn to_seed(text: &str) -> u64 {
    let hash = |hash: u64, byte: u8| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
    text.parse()
        .unwrap_or_else(|_| text.bytes().fold(0xCBF2_9CE4_8422_2325, hash))
}

/// What a job tests.
#[derive(Debug, Clone, Copy)]
struct Running {
    target: &'static Target,
    number: u64,
    start: Instant,
}

/// Results of a target.
#[derive(Debug, Default)]
struct Progress {
    next: AtomicU64,
    done: AtomicU64,
    /// Longest time, and the number of this input.
    slowest: Mutex<(Duration, u64)>,
}

#[derive(Debug)]
struct Run {
    seed: u64,
    end: Instant,
    targets: Vec<(&'static Target, Progress)>,
    turn: AtomicU64,
    running: Vec<Mutex<Option<Running>>>,
    has_failed: AtomicBool,
}

impl Run {
    #[allow(clippy::print_stderr)]
    fn report(&self, target: &Target, number: u64, reason: &str) {
        self.has_failed.store(true, Ordering::Relaxed);
        eprintln!("FAILED: {} input {number}: {reason}", target.name);
        eprintln!(
            "  Again: xmf-robustness --seed {} --number {number} {}",
            self.seed, target.name
        );
    }

    fn set_running(&self, job: usize, running: Option<Running>) {
        *self.running[job].lock().unwrap_or_else(PoisonError::into_inner) = running;
    }

    /// Tests inputs until the end, or until something fails.
    fn work(&self, job: usize) {
        while !self.is_over() {
            let turn = self.turn.fetch_add(1, Ordering::Relaxed) % (self.targets.len() as u64);
            let (target, progress) = &self.targets[usize::try_from(turn).unwrap_or(0)];
            let start = Instant::now();
            while start.elapsed() < TURN && !self.is_over() {
                let number = progress.next.fetch_add(1, Ordering::Relaxed);
                let input = target.input(self.seed, number);
                let start = Instant::now();
                self.set_running(job, Some(Running { target, number, start }));
                let result = test(target, &input);
                self.set_running(job, None);
                let time = start.elapsed();
                let mut slowest = progress.slowest.lock().unwrap_or_else(PoisonError::into_inner);
                *slowest = (*slowest).max((time, number));
                drop(slowest);
                progress.done.fetch_add(1, Ordering::Relaxed);
                if let Err(reason) = result {
                    self.report(target, number, &reason);
                }
            }
        }
    }

    fn is_over(&self) -> bool {
        self.has_failed.load(Ordering::Relaxed) || Instant::now() >= self.end
    }

    /// Stops the program when an input takes too much time or memory: nothing else can stop it.
    fn watch(&self) {
        while !self.is_over() || self.is_running() {
            thread::sleep(Duration::from_millis(50));
            let has_too_much = memory::used() > MAX_MEMORY;
            let mut must_stop = has_too_much;
            for running in &self.running {
                let running = *running.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(Running { target, number, start }) = running else {
                    continue;
                };
                if start.elapsed() > MAX_TIME {
                    self.report(target, number, "it takes too long");
                    must_stop = true;
                } else if has_too_much {
                    self.report(target, number, "it may be the one that uses too much memory");
                }
            }
            if must_stop {
                process::exit(1);
            }
        }
    }

    fn is_running(&self) -> bool {
        let is_some =
            |running: &Mutex<Option<Running>>| running.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        self.running.iter().any(is_some)
    }
}

/// Tests one input. Returns what is wrong.
fn test(target: &Target, input: &[u8]) -> Result<(), String> {
    memory::take_largest();
    // The panic already wrote its message.
    panic::catch_unwind(AssertUnwindSafe(|| (target.run)(input))).map_err(|_| "it panics".to_owned())?;
    let largest = memory::take_largest();
    if largest > MAX_ALLOCATION {
        return Err(format!("it allocates {largest} bytes at once"));
    }
    Ok(())
}

#[allow(clippy::print_stdout)]
fn run_all(options: Options) -> bool {
    let seconds = Duration::from_secs(options.seconds);
    let run = Run {
        seed: options.seed,
        end: Instant::now() + seconds,
        targets: options
            .targets
            .into_iter()
            .map(|target| (target, Progress::default()))
            .collect(),
        turn: AtomicU64::new(0),
        running: (0..options.jobs).map(|_| Mutex::new(None)).collect(),
        has_failed: AtomicBool::new(false),
    };
    println!("Seed {}, {} jobs, {} s", run.seed, options.jobs, options.seconds);
    thread::scope(|scope| {
        scope.spawn(|| run.watch());
        for job in 0..options.jobs {
            let run = &run;
            scope.spawn(move || run.work(job));
        }
    });
    for (target, progress) in &run.targets {
        let (time, number) = *progress.slowest.lock().unwrap_or_else(PoisonError::into_inner);
        let count = progress.done.load(Ordering::Relaxed);
        println!(
            "{:12} {count:>9} inputs, slowest {:>4} ms (number {number})",
            target.name,
            time.as_millis()
        );
    }
    !run.has_failed.load(Ordering::Relaxed)
}

#[allow(clippy::print_stdout)]
fn run_one(target: &Target, input: &[u8]) -> bool {
    let start = Instant::now();
    let result = test(target, input);
    let status = result.as_ref().map_or_else(String::as_str, |()| "no failure");
    println!(
        "{}: {} bytes, {:?}: {status}",
        target.name,
        input.len(),
        start.elapsed()
    );
    result.is_ok()
}

fn run(options: Options) -> Result<bool, String> {
    if let Some(folder) = &options.export {
        for target in &options.targets {
            let folder = format!("{folder}/{}", target.name);
            fs::create_dir_all(&folder).map_err(|error| format!("{folder}: {error}"))?;
            for (index, seed) in target.seeds().iter().enumerate() {
                let path = format!("{folder}/{index:03}");
                fs::write(&path, &seed.data).map_err(|error| format!("{path}: {error}"))?;
            }
        }
        return Ok(true);
    }
    let input = match (&options.file, options.number, options.targets.as_slice()) {
        (Some(path), None, [_]) => fs::read(path).map_err(|error| format!("{path}: {error}"))?,
        (None, Some(number), [target]) => target.input(options.seed, number),
        (None, None, _) => return Ok(run_all(options)),
        _ => return Err("one target, with --file or --number".to_owned()),
    };
    if let Some(path) = &options.save {
        fs::write(path, &input).map_err(|error| format!("{path}: {error}"))?;
    }
    Ok(run_one(options.targets[0], &input))
}

#[allow(clippy::print_stderr)]
fn main() -> ExitCode {
    match Options::parse(env::args().skip(1)).and_then(run) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
