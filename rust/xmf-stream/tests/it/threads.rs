//! One writer thread and one reader thread.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use xmf_stream::{BipBuffer, BufferReader, BufferWriter};

use crate::deadline::with_deadline;
use crate::random::{Pattern, Random};

const TOTAL: usize = 20_000_000;

/// Sets a flag when dropped, so that the other thread stops even if this one panics.
struct SetOnDrop<'a>(&'a AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Runs `write` until it has written `TOTAL` bytes, while another thread checks what it reads.
fn exchange(buffer: &BipBuffer, mut write: impl FnMut(&[u8]) -> usize + Send) {
    let is_writer_done = AtomicBool::new(false);
    let is_reader_done = AtomicBool::new(false);

    thread::scope(|scope| {
        let _reader_guard = SetOnDrop(&is_reader_done);
        scope.spawn(|| {
            let _writer_guard = SetOnDrop(&is_writer_done);
            let mut random = Random::new(2);
            let mut pattern = Pattern::new();
            let mut remaining = TOTAL;
            while remaining > 0 && !is_reader_done.load(Ordering::Acquire) {
                let data = pattern.peek(random.up_to(20_000).min(remaining));
                let written = write(&data);
                pattern.advance(written);
                remaining -= written;
                if written < data.len() {
                    thread::yield_now();
                }
            }
        });

        let mut reader = BufferReader::new(buffer.clone());
        let mut random = Random::new(3);
        let mut pattern = Pattern::new();
        let mut total = 0;
        loop {
            // Must be loaded before reading, to not miss the last bytes.
            let was_done = is_writer_done.load(Ordering::Acquire);
            let available = buffer.len();
            let mut out = vec![0; 1 + random.up_to(30_000)];
            let read = reader.read(&mut out).expect("infallible");

            // Nobody else reads, so what was available is still there.
            assert!(
                read >= available.min(out.len()),
                "{read} bytes read, {available} available"
            );
            assert!(out[..read] == pattern.take(read), "corrupted after {total} bytes");
            total += read;
            if read == 0 {
                if was_done {
                    break;
                }
                thread::yield_now();
            }
        }
        assert_eq!(total, TOTAL);
    });

    assert!(buffer.is_empty() && !buffer.is_signaled());
}

#[test]
fn muxer_writes_while_the_application_reads() {
    with_deadline(|| {
        let buffer = BipBuffer::new(1).expect("small buffer");
        let mut writer = BufferWriter::new(buffer.clone());
        exchange(&buffer, |data| {
            writer.write_all(data).expect("memory");
            data.len()
        });
    });
}

#[test]
fn partial_writes_with_bounded_memory() {
    with_deadline(|| {
        let buffer = BipBuffer::new(4096).expect("small buffer");
        exchange(&buffer, |data| buffer.write(data).unwrap_or(0));
        assert!(buffer.capacity() < 2 * 20_000, "{buffer:?}");
    });
}
