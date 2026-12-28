//! Named pipes, with both ends in this process.

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use std::{process, thread};

use xmf_stream::{NamedPipe, NamedPipeListener};

use crate::deadline::with_deadline;
use crate::random::{Pattern, Random};

/// A listener whose name is not used by any other test.
struct Server {
    name: String,
    listener: NamedPipeListener,
}

impl Server {
    fn new(max_clients: u8) -> Self {
        let name = unique_name();
        let listener = NamedPipeListener::bind(&name, max_clients).expect("unused name");
        Self { name, listener }
    }

    /// Returns the server end and the client end of a new connection.
    fn connection(&mut self) -> (NamedPipe, NamedPipe) {
        let client = NamedPipe::connect_duplex(&self.name).expect("listener is ready");
        let server = self.listener.accept().expect("client is connected");
        (server, client)
    }
}

fn unique_name() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    format!(
        "xmf-stream-test-{}-{}",
        process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    )
}

fn read_all(mut pipe: NamedPipe) -> Vec<u8> {
    let mut content = Vec::new();
    pipe.read_to_end(&mut content).expect("the other end is closed");
    content
}

#[test]
fn both_ends_read_and_write() {
    let mut server = Server::new(1);
    let (mut server_end, mut client_end) = server.connection();
    let mut buffer = [0; 5];

    client_end.write_all(b"hello").expect("open connection");
    server_end.read_exact(&mut buffer).expect("open connection");
    assert_eq!(&buffer, b"hello");

    server_end.write_all(b"world").expect("open connection");
    client_end.read_exact(&mut buffer).expect("open connection");
    assert_eq!(&buffer, b"world");
}

#[test]
fn several_clients_have_separate_connections() {
    let mut server = Server::new(3);
    let mut connections: Vec<_> = (0..3).map(|_| server.connection()).collect();

    for (id, (server_end, client_end)) in (0..).zip(&mut connections) {
        server_end.write_all(&[id; 4]).expect("open connection");
        client_end.write_all(&[id + 100; 4]).expect("open connection");
    }
    for (id, (mut server_end, client_end)) in (0..).zip(connections) {
        let mut received = [0; 4];
        server_end.read_exact(&mut received).expect("open connection");
        assert_eq!(received, [id + 100; 4]);
        drop(server_end);
        assert_eq!(read_all(client_end), [id; 4]);
    }
}

#[test]
fn data_from_a_client_that_left_before_accept_is_received() {
    let mut server = Server::new(1);
    let mut client = NamedPipe::connect_duplex(&server.name).expect("listener is ready");
    client.write_all(b"goodbye").expect("open connection");
    drop(client);

    let server_end = server.listener.accept().expect("the client did connect");
    assert_eq!(read_all(server_end), b"goodbye");
}

#[test]
fn writing_to_a_closed_peer_fails() {
    let mut server = Server::new(2);

    let (mut server_end, client_end) = server.connection();
    drop(client_end);
    let error = server_end.write_all(&[0; 100]).expect_err("client is gone");
    assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
    assert_eq!(server_end.read(&mut [0; 10]).expect("end of stream"), 0);
    drop(server_end);

    let (server_end, mut client_end) = server.connection();
    drop(server_end);
    let error = client_end.write_all(&[0; 100]).expect_err("server is gone");
    assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
    assert_eq!(client_end.read(&mut [0; 10]).expect("end of stream"), 0);
}

#[test]
fn a_blocked_write_fails_when_the_reader_leaves() {
    with_deadline(|| {
        let mut server = Server::new(1);
        let (mut server_end, mut client_end) = server.connection();

        thread::scope(|scope| {
            // Much more than the system buffers.
            let writer = scope.spawn(move || server_end.write_all(&vec![0; 10_000_000]));
            client_end.read_exact(&mut [0; 1000]).expect("open connection");
            drop(client_end);
            let error = writer.join().expect("no panic").expect_err("reader is gone");
            assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
        });
    });
}

#[test]
fn reads_can_be_smaller_or_larger_than_writes() {
    let mut server = Server::new(1);
    let (mut server_end, mut client_end) = server.connection();
    let mut buffer = [0; 100];

    server_end.write_all(b"0123456789").expect("open connection");
    for expected in [b"0123".as_slice(), b"4567", b"89"] {
        let read = client_end.read(&mut buffer[..4]).expect("open connection");
        assert_eq!(&buffer[..read], expected);
    }

    server_end.write_all(b"ab").expect("open connection");
    server_end.write_all(b"cd").expect("open connection");
    drop(server_end);
    assert_eq!(read_all(client_end), b"abcd");
}

#[test]
fn large_transfer() {
    with_deadline(|| {
        const TOTAL: usize = 20_000_000;

        let mut server = Server::new(1);
        let (mut server_end, mut client_end) = server.connection();

        // Moves `client_end`, so that the writer is not blocked forever if the reader panics.
        thread::scope(move |scope| {
            scope.spawn(move || {
                let mut random = Random::new(4);
                let mut pattern = Pattern::new();
                let mut remaining = TOTAL;
                while remaining > 0 {
                    // Often larger than the buffers of the pipe.
                    let size = random.up_to(100_000).min(remaining);
                    server_end.write_all(&pattern.take(size)).expect("open connection");
                    remaining -= size;
                }
            });

            let mut random = Random::new(5);
            let mut pattern = Pattern::new();
            let mut buffer = vec![0; 50_000];
            let mut total = 0;
            loop {
                let size = 1 + random.up_to(buffer.len() - 1);
                let read = client_end.read(&mut buffer[..size]).expect("open connection");
                if read == 0 {
                    break;
                }
                assert!(buffer[..read] == pattern.take(read), "corrupted after {total} bytes");
                total += read;
            }
            assert_eq!(total, TOTAL);
        });
    });
}

#[cfg(windows)]
#[test]
fn default_connections_are_read_only() {
    let mut server = Server::new(1);
    let mut client_end = NamedPipe::connect(&server.name).expect("listener is ready");
    let mut server_end = server.listener.accept().expect("client is connected");

    let error = client_end.write(b"data").expect_err("read-only");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    server_end.write_all(b"data").expect("open connection");
    drop(server_end);
    assert_eq!(read_all(client_end), b"data");
}

#[test]
fn accept_waits_for_a_client() {
    with_deadline(|| {
        let Server { name, mut listener } = Server::new(1);
        let accepting = thread::spawn(move || listener.accept().expect("a client connects"));
        thread::sleep(Duration::from_millis(100));
        let client_end = NamedPipe::connect(&name).expect("listener is ready");

        let mut server_end = accepting.join().expect("no panic");
        server_end.write_all(b"data").expect("open connection");
        drop(server_end);
        assert_eq!(read_all(client_end), b"data");
    });
}

#[test]
fn clients_can_follow_each_other() {
    let mut server = Server::new(1);
    for id in 0..100 {
        let (mut server_end, client_end) = server.connection();
        server_end.write_all(&[id]).expect("open connection");
        drop(server_end);
        assert_eq!(read_all(client_end), [id]);
    }
}

#[test]
fn clients_can_connect_ahead_of_accept() {
    with_deadline(|| {
        let Server { name, mut listener } = Server::new(10);
        let clients: Vec<_> = (0..3)
            .map(|_| {
                let name = name.clone();
                thread::spawn(move || NamedPipe::connect(&name).expect("accepted in time"))
            })
            .collect();

        // All the clients are waiting by now.
        thread::sleep(Duration::from_millis(100));
        for _ in 0..3 {
            let mut server_end = listener.accept().expect("clients are waiting");
            server_end.write_all(b"data").expect("open connection");
        }
        for client in clients {
            assert_eq!(read_all(client.join().expect("no panic")), b"data");
        }
    });
}

#[test]
fn closing_with_unread_data_ends_the_stream() {
    let mut server = Server::new(1);
    let (mut server_end, mut client_end) = server.connection();

    server_end.write_all(b"never read").expect("open connection");
    client_end.write_all(b"goodbye").expect("open connection");
    drop(client_end);

    let mut buffer = [0; 100];
    let read = server_end.read(&mut buffer).expect("pending data");
    assert_eq!(&buffer[..read], b"goodbye");
    assert_eq!(server_end.read(&mut buffer).expect("end of stream"), 0);
    assert_eq!(server_end.read(&mut buffer).expect("end of stream"), 0);
    let error = server_end.write(b"data").expect_err("client is gone");
    assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
}

#[test]
fn empty_reads_and_writes_do_nothing() {
    with_deadline(|| {
        let mut server = Server::new(1);
        let (mut server_end, mut client_end) = server.connection();

        assert_eq!(client_end.read(&mut []).expect("nothing to do"), 0);

        // An empty write does not look like the end of the stream to a reader that is already waiting.
        let reading = thread::spawn(move || {
            let mut buffer = [0; 10];
            client_end.read(&mut buffer).expect("open connection")
        });
        thread::sleep(Duration::from_millis(100));
        assert_eq!(server_end.write(&[]).expect("nothing to do"), 0);
        server_end.write_all(b"x").expect("open connection");
        assert_eq!(reading.join().expect("no panic"), 1);
    });
}

#[test]
fn a_name_has_one_listener() {
    let mut server = Server::new(5);
    let error = NamedPipeListener::bind(&server.name, 5).expect_err("the name is in use");
    assert_eq!(error.kind(), ErrorKind::AddrInUse, "{error}");

    // The active listener is not disturbed.
    let (mut server_end, client_end) = server.connection();
    let error = NamedPipeListener::bind(&server.name, 5).expect_err("the name is in use");
    assert_eq!(error.kind(), ErrorKind::AddrInUse, "{error}");
    server_end.write_all(b"data").expect("open connection");
    drop(server_end);
    assert_eq!(read_all(client_end), b"data");

    let Server { name, listener } = server;
    drop(listener);
    let error = NamedPipe::connect(&name).expect_err("the listener is gone");
    assert_eq!(error.kind(), ErrorKind::NotFound, "{error}");
    NamedPipeListener::bind(&name, 5).expect("the name is free");
}

#[test]
fn invalid_requests_fail() {
    let traversal = r"..\C:\Windows\win.ini";
    for name in [
        "", ".", "..", "...", " ", ".. ", "a.", "a ", "a\0b", "a/b", r"a\b", "../a", traversal,
    ] {
        let error = NamedPipeListener::bind(name, 1).expect_err("invalid name");
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{name:?}");
        let error = NamedPipe::connect(name).expect_err("invalid name");
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{name:?}");
        let error = NamedPipe::connect_duplex(name).expect_err("invalid name");
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{name:?}");
    }
    NamedPipeListener::bind(&"x".repeat(1000), 1).expect_err("name too long");

    let name = unique_name();
    let error = NamedPipeListener::bind(&name, 0).expect_err("no client allowed");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    // The directory of the sockets exists from now on.
    drop(Server::new(1));
    let error = NamedPipe::connect(&name).expect_err("no listener");
    assert_eq!(error.kind(), ErrorKind::NotFound);
}

#[cfg(windows)]
#[test]
fn the_number_of_clients_is_limited() {
    let mut server = Server::new(1);
    let first = server.connection();

    let waiting = NamedPipe::connect(&server.name).expect("one client can wait");
    server.listener.accept().expect_err("one client is connected");
    server.listener.accept().expect_err("one client is connected");

    drop(first);
    let mut server_end = server.listener.accept().expect("the first client is gone");
    server_end.write_all(b"data").expect("open connection");
    drop(server_end);
    assert_eq!(read_all(waiting), b"data");
}

/// The pipe is reached through the network redirector, like from another computer.
#[cfg(windows)]
#[test]
fn remote_clients_are_rejected() {
    let server = Server::new(1);
    let path = format!(r"\\localhost\pipe\{}", server.name);
    let error = std::fs::File::open(path).expect_err("remote client");
    // Not `NotFound`: the pipe was reached.
    assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{error}");
}

#[cfg(unix)]
#[test]
fn sockets_are_in_a_private_directory() {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixListener;

    let user = rustix::process::geteuid().as_raw();
    let directory = format!("/tmp/.xmf-{user}");
    let server = Server::new(1);
    let metadata = fs::symlink_metadata(&directory).expect("created by the listener");
    assert!(metadata.is_dir());
    assert_eq!((metadata.uid(), metadata.mode() & 0o777), (user, 0o700));

    // Nothing is left behind.
    let name = server.name.clone();
    let paths = [format!("{directory}/pipe-{name}"), format!("{directory}/lock-{name}")];
    assert!(paths.iter().all(|path| fs::symlink_metadata(path).is_ok()));
    drop(server);
    assert!(paths.iter().all(|path| fs::symlink_metadata(path).is_err()));

    // The socket of a process that was killed is replaced.
    drop(UnixListener::bind(&paths[0]).expect("private directory"));
    let error = NamedPipe::connect(&name).expect_err("no listener");
    assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
    let listener = NamedPipeListener::bind(&name, 1).expect("the old socket is replaced");
    NamedPipe::connect(&name).expect("listener is ready");
    drop(listener);
}
