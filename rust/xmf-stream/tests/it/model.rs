//! Random operations, compared with a simple queue.

use std::collections::VecDeque;

use xmf_stream::{BipBuffer, BufferError};

use crate::random::{Pattern, Random};

#[test]
fn behaves_like_a_queue() {
    for seed in 0..300 {
        check(seed);
    }
}

fn check(seed: u64) {
    let mut random = Random::new(seed);
    let capacity = 1 + random.up_to(9000);
    let buffer = BipBuffer::new(capacity).expect("small buffer");
    let mut model = VecDeque::new();
    let mut pattern = Pattern::new();
    let mut largest_write = capacity;

    for step in 0..400 {
        let context = format!("seed {seed}, step {step}, {buffer:?}");
        let size = random.up_to(6000);
        let capacity_before = buffer.capacity();

        match random.up_to(9) {
            0..=2 => {
                largest_write = largest_write.max(size);
                let data = pattern.peek(size);
                let written = match buffer.write(&data) {
                    Ok(written) => written,
                    Err(error) => {
                        assert_eq!(error, BufferError::Full, "{context}");
                        assert_eq!(buffer.contiguous_space(), 0, "{context}");
                        0
                    }
                };
                assert!(written <= size, "{context}");
                model.extend(&data[..written]);
                pattern.advance(written);
            }
            3 => {
                let data = pattern.take(size);
                buffer.write_all(&data).expect("memory");
                model.extend(data);
            }
            4..=6 => {
                let mut out = vec![0; size];
                let read = buffer.read(&mut out);
                assert_eq!(read, size.min(model.len()), "{context}");
                assert!(model.drain(..read).eq(out[..read].iter().copied()), "{context}");
            }
            7 => {
                let expected = (size > 0 && size <= model.len()).then(|| model.range(..size).copied().collect());
                assert_eq!(buffer.peek_exact(size), expected, "{context}");
                assert_eq!(buffer.capacity(), capacity_before, "{context}");
                if expected.is_some() {
                    buffer.consume(size);
                    model.drain(..size);
                }
            }
            8 => {
                let Some(block) = buffer.peek_block(size) else {
                    assert!(model.is_empty(), "{context}");
                    continue;
                };
                assert!(model.range(..block.len()).eq(&block), "{context}");
                let consumed = random.up_to(block.len());
                buffer.consume(consumed);
                model.drain(..consumed);
            }
            _ if random.up_to(9) == 0 => {
                buffer.clear();
                model.clear();
            }
            _ => buffer.grow(size).expect("memory"),
        }

        assert_eq!(buffer.len(), model.len(), "{context}");
        assert_eq!(buffer.is_empty(), model.is_empty(), "{context}");
        assert_eq!(buffer.is_signaled(), !model.is_empty(), "{context}");
        assert!(buffer.capacity() >= capacity_before.max(model.len()), "{context}");
    }

    let mut rest = vec![0; model.len()];
    assert_eq!(buffer.read(&mut rest), rest.len());
    assert!(model.iter().eq(&rest), "seed {seed}");
}

#[test]
fn memory_is_bounded_by_the_largest_write() {
    let mut random = Random::new(1);
    let buffer = BipBuffer::new(4096).expect("small buffer");
    let mut out = [0; 1000];
    for _ in 0..20_000 {
        // A full buffer is expected here, since the reader is slower than the writer.
        let _ = buffer.write(&vec![0; random.up_to(5000)]);
        buffer.read(&mut out);
        assert!(buffer.capacity() < 2 * 5000, "{buffer:?}");
    }
}
