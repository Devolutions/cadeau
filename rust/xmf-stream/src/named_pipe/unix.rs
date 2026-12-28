use std::fs::{self, DirBuilder, File};
use std::io::{Error, ErrorKind, Result};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use rustix::fs::{flock, FlockOperation};
use rustix::process::geteuid;

pub(super) use std::os::unix::net::UnixStream as Stream;

#[derive(Debug)]
pub(super) struct Listener {
    listener: UnixListener,
    path: PathBuf,
    _lock: Lock,
}

impl Listener {
    pub(super) fn bind(name: &str, _max_clients: u8) -> Result<Self> {
        let directory = directory();
        match DirBuilder::new().mode(0o700).create(&directory) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => check_private(&directory, geteuid().as_raw())?,
        }

        let lock = Lock::acquire(directory.join(format!("lock-{name}")))?;

        // A socket that is still there was left by a process that was killed.
        let path = socket_path(&directory, name);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }

        Ok(Self {
            listener: UnixListener::bind(&path)?,
            path,
            _lock: lock,
        })
    }

    pub(super) fn accept(&mut self) -> Result<Stream> {
        self.listener.accept().map(|(stream, _)| stream)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // The lock is still held. If this fails, the next listener deletes the socket.
        let _ = fs::remove_file(&self.path);
    }
}

/// Proves that no other listener uses a name, even if its socket exists.
///
/// The system releases the lock if the process is killed. Connecting to the socket would also tell whether it is in
/// use, but its listener would see a client.
#[derive(Debug)]
struct Lock {
    _file: File,
    path: PathBuf,
}

impl Lock {
    fn acquire(path: PathBuf) -> Result<Self> {
        loop {
            let file = File::create(&path)?;
            flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|error| match Error::from(error) {
                error if error.kind() == ErrorKind::WouldBlock => {
                    Error::new(ErrorKind::AddrInUse, "pipe name is in use")
                }
                error => error,
            })?;

            // The previous owner may have deleted the file after it was opened here. Locking it is then useless,
            // because others would lock a new file.
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.ino() == file.metadata()?.ino() => return Ok(Self { _file: file, path }),
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // The file is still locked, so it is the one at this path.
        let _ = fs::remove_file(&self.path);
    }
}

pub(super) fn connect(name: &str) -> Result<Stream> {
    let directory = directory();
    check_private(&directory, geteuid().as_raw())?;
    Stream::connect(socket_path(&directory, name))
}

pub(super) fn connect_duplex(name: &str) -> Result<Stream> {
    connect(name)
}

/// Returns the directory of the sockets of the current user. Its name is predictable, so it must be checked.
fn directory() -> PathBuf {
    PathBuf::from(format!("/tmp/.xmf-{}", geteuid().as_raw()))
}

fn socket_path(directory: &Path, name: &str) -> PathBuf {
    directory.join(format!("pipe-{name}"))
}

/// Checks that only `user` can access what is in `directory`.
///
/// The others cannot replace the directory afterwards, because `/tmp` has the sticky bit.
fn check_private(directory: &Path, user: u32) -> Result<()> {
    // Does not follow a symbolic link, which is then rejected for not being a directory.
    let metadata = fs::symlink_metadata(directory)?;
    if metadata.is_dir() && metadata.uid() == user && metadata.mode() & 0o077 == 0 {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::PermissionDenied,
        format!("{} is not a private directory of user {user}", directory.display()),
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{symlink, PermissionsExt};

    use super::*;

    #[test]
    fn only_private_directories_are_trusted() {
        let user = geteuid().as_raw();
        let directory = std::env::temp_dir().join(format!("xmf-stream-private-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&directory).expect("new directory");
        check_private(&directory, user).expect("private directory");

        let link = directory.join("link");
        symlink(&directory, &link).expect("new link");
        let file = directory.join("file");
        fs::write(&file, "").expect("new file");
        for path in [&link, &file] {
            let error = check_private(path, user).expect_err("not a directory");
            assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{error}");
        }

        let error = check_private(&directory, user + 1).expect_err("other owner");
        assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{error}");
        for mode in [0o710, 0o701, 0o777] {
            fs::set_permissions(&directory, fs::Permissions::from_mode(mode)).expect("own directory");
            check_private(&directory, user).expect_err("open to others");
        }

        fs::remove_dir_all(&directory).expect("own directory");
    }
}
