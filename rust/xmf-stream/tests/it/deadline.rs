use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

/// Much longer than any test takes.
const DEADLINE: Duration = Duration::from_secs(30);

/// Runs a test that a bug could block, and fails if it takes too long.
pub(crate) fn with_deadline(test: impl FnOnce() + Send + 'static) {
    let (sender, receiver) = mpsc::channel();
    let thread = thread::spawn(move || {
        test();
        sender.send(()).expect("the receiver outlives the deadline");
    });
    if receiver.recv_timeout(DEADLINE) == Err(RecvTimeoutError::Timeout) {
        panic!("the test is blocked");
    }
    thread.join().expect("the test failed");
}
