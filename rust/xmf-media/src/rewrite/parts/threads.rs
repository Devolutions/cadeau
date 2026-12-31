//! The queues between the calling thread and those that encode.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use super::{Actions, Engine, Next, OwnedPacket, PartEncoder, PartInput, PartResult, Work};
use crate::EncodeError;

/// How many bytes can wait.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// Packets of the recording. Above, the reading waits.
    pub(super) input: usize,
    /// Encoded pictures. Above, only the first part goes on.
    pub(super) output: usize,
}

/// What the threads share.
pub(super) struct Shared {
    limits: Limits,
    state: Mutex<State>,
    /// There is work for the threads.
    has_work: Condvar,
    /// There is something for the writer.
    has_result: Condvar,
}

#[derive(Default)]
struct State {
    /// The parts that are not completely written.
    parts: VecDeque<SharedPart>,
    /// Index of the first of them.
    first: usize,
    /// Index of the next one that a thread takes.
    next: usize,
    input_len: usize,
    output_len: usize,
    done_packets: u64,
    is_stopped: bool,
    has_panicked: bool,
}

#[derive(Default)]
struct SharedPart {
    input: VecDeque<PartInput>,
    results: VecDeque<PartResult>,
}

impl State {
    fn part(&mut self, index: usize) -> Option<&mut SharedPart> {
        self.parts.get_mut(index.checked_sub(self.first)?)
    }
}

/// Ends the threads.
pub(super) struct Stop<'a>(pub(super) &'a Shared);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.state().is_stopped = true;
        self.0.has_work.notify_all();
    }
}

/// Tells the writer when a thread panics, so that it does not wait forever.
struct PanicNotice<'a>(&'a Shared);

impl Drop for PanicNotice<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.state().has_panicked = true;
            self.0.has_result.notify_all();
        }
    }
}

impl Shared {
    pub(super) fn new(limits: Limits) -> Self {
        Self {
            limits,
            state: Mutex::default(),
            has_work: Condvar::new(),
            has_result: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Nothing panics in the middle of a change.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Encodes parts until there are no more.
    pub(super) fn work(&self, work: &Work<'_>) {
        let _notice = PanicNotice(self);
        while let Some(index) = self.take_part(work.parts.len()) {
            let mut part = PartEncoder::new(work, index);
            while let Some(input) = self.next_input(index) {
                let result = part.take(&input);
                let is_last = result.is_err() || matches!(input, PartInput::End);
                self.add_result(index, result, &input);
                if is_last {
                    break;
                }
            }
        }
    }

    /// Waits for a part that no thread has.
    fn take_part(&self, count: usize) -> Option<usize> {
        let mut state = self.state();
        loop {
            if state.is_stopped || state.next == count {
                return None;
            }
            if state.next < state.first + state.parts.len() {
                state.next += 1;
                let index = state.next - 1;
                // The reading can go on.
                self.has_result.notify_all();
                return Some(index);
            }
            state = self.has_work.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Waits for a packet of a part, and for room for what it becomes.
    fn next_input(&self, index: usize) -> Option<PartInput> {
        let mut state = self.state();
        loop {
            if state.is_stopped {
                return None;
            }
            // The writer always needs the first part, so it never waits for room.
            if state.first == index || state.output_len <= self.limits.output {
                if let Some(input) = state.part(index)?.input.pop_front() {
                    state.input_len -= input.len();
                    return Some(input);
                }
            }
            state = self.has_work.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn add_result(&self, index: usize, result: PartResult, input: &PartInput) {
        let mut state = self.state();
        state.output_len += result.as_ref().map_or(0, Actions::len);
        state.done_packets += u64::from(matches!(input, PartInput::Packet { .. }));
        if let Some(part) = state.part(index) {
            part.results.push_back(result);
        }
        self.has_result.notify_all();
    }
}

/// Gives the work to other threads.
pub(super) struct Threads<'a> {
    shared: &'a Shared,
    /// What comes next, in the order of the recording.
    order: VecDeque<Expected>,
    /// Size of the packets in `order`.
    others_len: usize,
    done_packets: u64,
}

enum Expected {
    /// A result of the first part.
    Part,
    /// The last result of the first part.
    PartEnd,
    Other(OwnedPacket),
}

impl<'a> Threads<'a> {
    pub(super) fn new(shared: &'a Shared) -> Self {
        Self {
            shared,
            order: VecDeque::new(),
            others_len: 0,
            done_packets: 0,
        }
    }

    /// Returns what is next, if it is ready.
    fn ready(&mut self, state: &mut State) -> Option<Next> {
        if let Some(Expected::Other(_)) = self.order.front() {
            let Some(Expected::Other(packet)) = self.order.pop_front() else {
                return None;
            };
            self.others_len -= packet.data.len();
            return Some(Next::Other(packet));
        }
        let is_end = matches!(self.order.front()?, Expected::PartEnd);
        let result = state.parts.front_mut()?.results.pop_front()?;
        self.order.pop_front();
        state.output_len -= result.as_ref().map_or(0, Actions::len);
        if is_end {
            state.parts.pop_front();
            state.first += 1;
        }
        // There is more room, or another part is the first one.
        self.shared.has_work.notify_all();
        Some(Next::Part(result))
    }
}

impl Engine for Threads<'_> {
    fn send(&mut self, input: PartInput) {
        self.order.push_back(match input {
            PartInput::Packet { .. } => Expected::Part,
            PartInput::End => Expected::PartEnd,
        });
        let mut state = self.shared.state();
        state.input_len += input.len();
        if let Some(part) = state.parts.back_mut() {
            part.input.push_back(input);
        }
        self.shared.has_work.notify_all();
    }

    fn start_part(&mut self) {
        self.shared.state().parts.push_back(SharedPart::default());
        self.shared.has_work.notify_all();
    }

    fn send_other(&mut self, packet: OwnedPacket) {
        self.others_len += packet.data.len();
        self.order.push_back(Expected::Other(packet));
    }

    fn next(&mut self, is_end: bool) -> Next {
        /// Parts that wait for a thread. With one, a thread that ends a part has work at once.
        const MAX_WAITING_PARTS: usize = 1;

        let shared = self.shared;
        let mut state = shared.state();
        loop {
            if state.has_panicked {
                // The panic goes on once all the threads have ended.
                return Next::Part(Err(EncodeError::Failed.into()));
            }
            if let Some(next) = self.ready(&mut state) {
                return next;
            }
            let has_changed = state.done_packets != self.done_packets;
            self.done_packets = state.done_packets;
            let is_full = state.input_len + self.others_len > shared.limits.input
                || state.first + state.parts.len() > state.next + MAX_WAITING_PARTS;
            if self.order.is_empty() || !(is_full || is_end) {
                return Next::Nothing;
            }
            if has_changed {
                return Next::Later;
            }
            state = shared.has_result.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn done_packets(&self) -> u64 {
        self.done_packets
    }
}
