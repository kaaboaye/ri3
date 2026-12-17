//! The Wayland socket apps connect to.

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use rustix::fs::{FlockOperation, flock};
use rustix::net::sockopt::socket_peercred;

pub struct Listener {
    pub socket: UnixListener,
    /// For `WAYLAND_DISPLAY`.
    pub name: String,
    path: PathBuf,
    /// Holding the lock means the name is taken.
    _lock: File,
}

impl Listener {
    /// Takes the first free `wayland-N`, like every compositor does.
    pub fn new() -> io::Result<Listener> {
        let directory = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let directory = directory.ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
        for name in (1..33).map(|n| format!("wayland-{n}")) {
            let path = directory.join(&name);
            let lock = File::options().create(true).truncate(false).write(true).open(directory.join(format!("{name}.lock")))?;
            if flock(&lock, FlockOperation::NonBlockingLockExclusive).is_err() {
                continue;
            }
            // Left over from a compositor that did not clean up, as nobody holds the lock.
            if path.exists() {
                std::fs::remove_file(&path)?;
            }
            let socket = UnixListener::bind(&path)?;
            socket.set_nonblocking(true)?;
            return Ok(Listener { socket, name, path, _lock: lock });
        }
        Err(io::Error::other("all of wayland-1 to wayland-32 are taken"))
    }

    /// A new client and its process.
    pub fn accept(&self) -> Option<(OwnedFd, i32)> {
        let (socket, _) = self.socket.accept().ok()?;
        socket.set_nonblocking(true).ok()?;
        let pid = socket_peercred(&socket).map(|c| c.pid.as_raw_nonzero().get()).unwrap_or(0);
        Some((socket.into(), pid))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("lock"));
    }
}
