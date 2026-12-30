//! Compares the checksums with those of `data/checksums.txt`. The page and `web/check.mjs` do the same with WebAssembly.
//!
//! With the environment variable `UPDATE_CHECKSUMS`, the tests write the file instead.

#![allow(unused_crate_dependencies)]

use std::{env, fs, thread};

use cadeau_wasm::checks;

#[test]
fn the_results_are_the_same_everywhere() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/checksums.txt");
    let results: Vec<String> = thread::scope(|scope| {
        let threads: Vec<_> = checks::groups()
            .into_iter()
            .map(|group| scope.spawn(move || checks::run(&group)))
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().expect("the check does not panic"))
            .collect()
    });
    let results = results.concat();
    if env::var_os("UPDATE_CHECKSUMS").is_some() {
        fs::write(path, results).expect("the file can be written");
        return;
    }
    let expected = fs::read_to_string(path).expect("the file exists");
    let differences: Vec<_> = expected
        .lines()
        .zip(results.lines())
        .filter(|(expected, result)| expected != result)
        .collect();
    assert!(differences.is_empty(), "expected and found: {differences:#?}");
    assert_eq!(expected.lines().count(), results.lines().count());
}
