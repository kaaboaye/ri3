//! Writing to stderr without ever waiting. The log of ri3 and ri3-session goes wherever their stderr leads: usually a
//! file, but it may be a pipe to a program that stopped reading, and waiting for that would stop the whole desktop.
//! A line that does not fit is dropped and counted, and the next one that fits says how many were lost.

use std::io::{self, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rustix::fs::{FileType, Mode, OFlags, fstat, open};
use rustix::io::Errno;
use rustix::net::{SendFlags, send};

pub struct Stderr {
    target: Target,
    /// Lines not written since the last one that was.
    dropped: AtomicU64,
    /// Only the start of the last line went out.
    torn: AtomicBool,
}

enum Target {
    /// The pipe, opened anew: the descriptor ri3 shares with ri3-session and the apps it starts must stay as it is.
    Pipe(OwnedFd),
    /// A socket, like journald's: it says when it is full by itself.
    Socket(BorrowedFd<'static>),
    /// A file or a terminal.
    Plain(BorrowedFd<'static>),
}

/// The stderr of this process.
pub fn stderr() -> &'static Stderr {
    static STDERR: OnceLock<Stderr> = OnceLock::new();
    // Safety: descriptor 2 stays open for as long as the process runs.
    STDERR.get_or_init(|| Stderr::new(unsafe { BorrowedFd::borrow_raw(2) }))
}

impl Stderr {
    pub fn new(fd: BorrowedFd<'static>) -> Stderr {
        let kind = fstat(fd).map(|stat| FileType::from_raw_mode(stat.st_mode));
        let target = match kind {
            Ok(FileType::Fifo) => {
                let flags = OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
                let path = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&fd));
                open(path, flags, Mode::empty()).map_or(Target::Plain(fd), Target::Pipe)
            }
            Ok(FileType::Socket) => Target::Socket(fd),
            _ => Target::Plain(fd),
        };
        Stderr { target, dropped: AtomicU64::new(0), torn: AtomicBool::new(false) }
    }

    /// Writes one or more whole lines, or nothing if they do not fit now.
    pub fn line(&self, text: &[u8]) {
        let dropped = self.dropped.load(Ordering::Relaxed);
        if dropped > 0 {
            let note = format!("({dropped} lines of this log were dropped: nobody read them)\n");
            if !self.write(note.as_bytes()) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            self.dropped.fetch_sub(dropped, Ordering::Relaxed);
        }
        if !self.write(text) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Whether all of it went out.
    fn write(&self, mut bytes: &[u8]) -> bool {
        if self.torn.load(Ordering::Relaxed) {
            if !matches!(self.write_some(b"\n"), Ok(1)) {
                return false;
            }
            self.torn.store(false, Ordering::Relaxed);
        }
        let mut started = false;
        while !bytes.is_empty() {
            match self.write_some(bytes) {
                Ok(n) => {
                    started = true;
                    bytes = &bytes[n..];
                }
                Err(Errno::INTR) => {}
                Err(_) => {
                    self.torn.store(started, Ordering::Relaxed);
                    return false;
                }
            }
        }
        true
    }

    fn write_some(&self, bytes: &[u8]) -> rustix::io::Result<usize> {
        match &self.target {
            Target::Pipe(fd) => rustix::io::write(fd, bytes),
            Target::Socket(fd) => send(fd, bytes, SendFlags::DONTWAIT | SendFlags::NOSIGNAL),
            Target::Plain(fd) => rustix::io::write(fd.as_fd(), bytes),
        }
    }
}

impl Write for &Stderr {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.line(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rustix::pipe::{PipeFlags, fcntl_setpipe_size, pipe_with};

    use super::*;

    #[test]
    fn a_full_pipe_drops_lines_and_says_so_later() {
        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC).unwrap();
        fcntl_setpipe_size(&writer, 4096).unwrap();
        // The descriptor lives as long as the test needs it.
        let writer: &'static OwnedFd = Box::leak(Box::new(writer));
        let log = Stderr::new(writer.as_fd());
        assert!(matches!(log.target, Target::Pipe(_)));
        for i in 0..1000 {
            log.line(format!("line {i}\n").as_bytes());
        }
        let dropped = log.dropped.load(Ordering::Relaxed);
        assert!(dropped > 0, "the pipe takes only 4 KB");
        let mut first = vec![0; 1 << 16];
        let n = rustix::io::read(&reader, &mut first).unwrap();
        let first = String::from_utf8_lossy(&first[..n]).into_owned();
        assert!(first.starts_with("line 0\n") && first.ends_with('\n'), "whole lines only");
        log.line(b"after\n");
        let mut rest = vec![0; 4096];
        let n = rustix::io::read(&reader, &mut rest).unwrap();
        assert_eq!(String::from_utf8_lossy(&rest[..n]), format!("({dropped} lines of this log were dropped: nobody read them)\nafter\n"));
        assert_eq!(log.dropped.load(Ordering::Relaxed), 0);
    }
}
