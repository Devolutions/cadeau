use std::io::{ErrorKind, Read, Write};

use xmf_stream::{BipBuffer, BufferError, BufferReader, BufferWriter};

fn buffer(capacity: usize) -> BipBuffer {
    BipBuffer::new(capacity).expect("small buffer")
}

#[test]
fn impossible_capacities_are_rejected() {
    assert_eq!(BipBuffer::new(0).err(), Some(BufferError::ZeroCapacity));
    assert_eq!(BipBuffer::new(usize::MAX).err(), Some(BufferError::OutOfMemory));

    let buffer = buffer(4096);
    buffer.write_all(b"kept").expect("room");
    assert_eq!(buffer.grow(usize::MAX), Err(BufferError::OutOfMemory));
    assert_eq!(buffer.grow(usize::MAX / 2 + 1), Err(BufferError::OutOfMemory));
    assert_eq!(buffer.capacity(), 4096);
    assert_eq!(buffer.peek_block(0).as_deref(), Some(b"kept".as_slice()));
}

#[test]
fn write_does_not_grow_a_buffer_that_is_large_enough() {
    let buffer = buffer(4096);
    assert_eq!(buffer.write(&[1; 4000]), Ok(4000));
    assert_eq!(buffer.write(&[2; 200]), Ok(96));
    assert_eq!(buffer.write(&[3; 200]), Err(BufferError::Full));
    assert_eq!(buffer.write(&[]), Ok(0));
    assert_eq!((buffer.len(), buffer.capacity()), (4096, 4096));
}

#[test]
fn write_grows_for_data_larger_than_the_buffer() {
    let buffer = buffer(4096);
    assert_eq!(buffer.write(&[1; 8192]), Ok(8192));
    assert_eq!(buffer.capacity(), 8192);
}

#[test]
fn growing_keeps_the_content_in_order() {
    let buffer = buffer(4096);
    buffer.write_all(&[1; 4096]).expect("room");
    buffer.consume(4000);
    buffer.write_all(&[2; 1000]).expect("room");

    buffer.grow(8192).expect("memory");
    let content = buffer.peek_block(0).expect("not empty");
    assert_eq!(content, [[1; 96].as_slice(), &[2; 1000]].concat());
    assert_eq!((buffer.len(), buffer.capacity()), (1096, 8192));

    buffer.grow(10).expect("nothing to do");
    assert_eq!(buffer.capacity(), 8192);
}

#[test]
fn peeking_replaces_the_content_of_the_block() {
    let buffer = buffer(4096);
    buffer.write_all(&[1; 4096]).expect("room");
    buffer.consume(4000);
    buffer.write_all(&[2; 4]).expect("room");

    let mut block = vec![9; 200];
    assert!(buffer.peek_block_into(0, &mut block));
    assert_eq!(block, [1; 96]);
    assert!(buffer.peek_exact_into(98, &mut block));
    assert_eq!(block, [[1; 96].as_slice(), &[2; 2]].concat());

    assert!(!buffer.peek_exact_into(101, &mut block));
    assert!(block.is_empty());
    buffer.clear();
    assert!(!buffer.peek_block_into(0, &mut block));
}

#[test]
fn consume_stops_at_the_end_of_the_first_block() {
    let buffer = buffer(4096);
    buffer.write_all(&[1; 4096]).expect("room");
    buffer.consume(4000);
    buffer.write_all(&[2; 1000]).expect("room");

    assert_eq!(buffer.peek_block(0), Some(vec![1; 96]));
    assert_eq!(buffer.peek_block(10), Some(vec![1; 10]));
    buffer.consume(500);
    assert_eq!(buffer.len(), 1000);
}

#[test]
fn peek_exact_joins_the_blocks() {
    let buffer = buffer(4096);
    buffer.write_all(&[1; 4096]).expect("room");
    buffer.consume(4000);
    buffer.write_all(&[2; 1000]).expect("room");

    assert_eq!(buffer.peek_exact(1097), None);
    assert_eq!(buffer.peek_exact(0), None);
    let content = buffer.peek_exact(100).expect("enough bytes");
    assert_eq!(content, [[1; 96].as_slice(), &[2; 4]].concat());
    assert_eq!(buffer.capacity(), 4096);
    buffer.consume(100);
    assert_eq!(buffer.peek_block(0), Some(vec![2; 996]));
}

#[test]
fn signaled_state_follows_the_content() {
    let buffer = buffer(4096);
    assert!(!buffer.is_signaled());

    buffer.write_all(&[1; 10]).expect("room");
    assert!(buffer.is_signaled());
    buffer.grow(8192).expect("memory");
    assert!(buffer.is_signaled());
    buffer.read(&mut [0; 9]);
    assert!(buffer.is_signaled());
    buffer.read(&mut [0; 9]);
    assert!(!buffer.is_signaled());

    buffer.write_all(&[1; 10]).expect("room");
    buffer.clear();
    assert!(!buffer.is_signaled());

    // Stays until the buffer is emptied.
    buffer.set_signaled(true);
    assert!(buffer.is_signaled());
    buffer.write_all(&[1; 10]).expect("room");
    buffer.read(&mut [0; 10]);
    assert!(!buffer.is_signaled());
}

#[test]
fn resetting_the_signal_does_not_hide_data() {
    let buffer = buffer(4096);
    buffer.write_all(&[1; 10]).expect("room");
    buffer.read(&mut [0; 100]);

    // The writer is faster than the reader, which resets the signal after emptying the buffer.
    buffer.write_all(&[2; 10]).expect("room");
    buffer.set_signaled(false);
    assert!(buffer.is_signaled());

    buffer.consume(10);
    buffer.set_signaled(true);
    buffer.set_signaled(false);
    assert!(!buffer.is_signaled());
}

#[test]
fn reader_and_writer_share_the_buffer() {
    let buffer = buffer(1);
    let mut writer = BufferWriter::new(buffer.clone());
    let mut reader = BufferReader::new(buffer.clone());
    let mut out = [0; 8];
    assert_eq!(reader.read(&mut out).expect("infallible"), 0);

    // The buffer outlives the handle of its creator, unlike in the C code.
    drop(buffer);
    assert_eq!(writer.write(&[5; 100_000]).expect("memory"), 100_000);
    writer.flush().expect("infallible");
    drop(writer);

    let mut content = Vec::new();
    reader.read_to_end(&mut content).expect("infallible");
    assert_eq!(content, [5; 100_000]);
    // An empty buffer is not the end of the stream, so the reader stays usable.
    assert_eq!(reader.read(&mut out).expect("infallible"), 0);
}

#[test]
fn errors_convert_to_io_errors() {
    let error = std::io::Error::from(BufferError::OutOfMemory);
    assert_eq!(error.kind(), ErrorKind::OutOfMemory);
    assert_eq!(error.to_string(), "failed to allocate the buffer");
}
