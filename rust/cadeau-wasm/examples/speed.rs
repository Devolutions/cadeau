//! Prints the measurements of `cadeau_wasm::speed`: name, best, median and first round, in milliseconds.
//!
//! The arguments are the starts of the names of the groups to measure. Without arguments, it measures all.

#![allow(clippy::print_stdout, unused_crate_dependencies)]

use std::env;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cadeau_wasm::speed;

fn clock() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

fn main() {
    let starts: Vec<String> = env::args().skip(1).collect();
    for group in speed::groups() {
        if starts.is_empty() || starts.iter().any(|start| group.starts_with(start)) {
            for measure in speed::run(&group, clock) {
                let speed::Measure {
                    name,
                    best,
                    median,
                    first,
                } = measure;
                println!("{name}\t{best:.6}\t{median:.6}\t{first:.6}");
            }
        }
    }
}
