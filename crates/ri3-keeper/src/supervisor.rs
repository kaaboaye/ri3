//! Starts ri3, and starts it again: in a new version if there is one, in the one that worked if the new one does
//! not come up, and without the old layout if it keeps crashing.

use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode};
use std::rc::Rc;
use std::time::{Duration, Instant};

use drm::control::Device as _;
use ri3_keeper::control::{DISPLAY_ENV, NOTICE_ENV, SOCKET_ENV, STATE_ENV, ToCompositor, X11_ENV, send};
use rustix::fs::{MemfdFlags, memfd_create};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
use rustix::process::{Pid, PidfdFlags, Resource, Rlimit, getrlimit, pidfd_open, setrlimit};

use crate::{log, silence};

/// ri3 has to be ready for clients within this time.
const START: Duration = Duration::from_secs(20);
/// A version that ran this long works.
const PROVEN: Duration = Duration::from_secs(30);
/// More crashes than this within [`CRASH_WINDOW`] are not going to stop.
const MAX_CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(60);

pub struct Supervisor {
    arguments: Vec<OsString>,
    display: String,
    x11_display: Option<u32>,
    /// ri3's layout, kept while it is away.
    state: File,
    /// Our end of the socket to ri3.
    pub control: OwnedFd,
    process: Option<Child>,
    /// Readable once the process ended.
    pub child: OwnedFd,
    started: Instant,
    ready: bool,
    pub restart_wanted: bool,
    /// The running program, to go back to when a new version does not work. The file may be gone by then.
    running: Option<File>,
    proven: Option<File>,
    /// The proven version runs because the new one failed.
    fell_back: bool,
    crashes: Vec<Instant>,
    /// For the user, shown by the next ri3.
    notice: Option<&'static str>,
    limit: Rlimit,
}

/// What happens after ri3 ended.
pub enum Next {
    Exit(ExitCode),
    Started,
}

/// The compositor program: next to this one, or wherever the shell finds it.
fn program() -> PathBuf {
    if let Some(path) = std::env::var_os("RI3_PROGRAM") {
        return path.into();
    }
    // The path this was started with, not the file behind it: a new version takes its place.
    let sibling = std::env::args_os().next().map(PathBuf::from).and_then(|path| Some(path.parent()?.join("ri3")));
    sibling.filter(|path| path.components().count() > 1 && path.exists()).unwrap_or_else(|| "ri3".into())
}

impl Supervisor {
    pub fn new(arguments: Vec<OsString>, display: &str, x11_display: Option<u32>) -> Result<Supervisor, String> {
        // Two sockets for every client, and the buffers they share.
        let limit = getrlimit(Resource::Nofile);
        let _ = setrlimit(Resource::Nofile, Rlimit { current: limit.maximum, maximum: limit.maximum });
        let state = memfd_create("ri3-layout", MemfdFlags::CLOEXEC).map_err(|err| format!("memfd: {err}"))?;
        Ok(Supervisor {
            arguments,
            display: display.to_string(),
            x11_display,
            state: state.into(),
            control: silence(),
            process: None,
            child: silence(),
            started: Instant::now(),
            ready: false,
            restart_wanted: false,
            running: None,
            proven: None,
            fell_back: false,
            crashes: Vec::new(),
            notice: None,
            limit,
        })
    }

    pub fn start(&mut self) -> Result<(), String> {
        let (control, theirs) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)
            .map_err(|err| format!("socketpair: {err}"))?;
        let program = match &self.proven {
            Some(file) if self.fell_back => format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd()).into(),
            _ => program(),
        };
        let mut command = Command::new(&program);
        command
            .arg0("ri3")
            .args(&self.arguments)
            .env(SOCKET_ENV, theirs.as_raw_fd().to_string())
            .env(STATE_ENV, self.state.as_raw_fd().to_string())
            .env(DISPLAY_ENV, &self.display)
            .envs(self.x11_display.map(|display| (X11_ENV, display.to_string())))
            .envs(self.notice.map(|notice| (NOTICE_ENV, notice)));
        let inherited = [theirs.as_raw_fd(), self.state.as_raw_fd()];
        let limit = self.limit;
        // Safety: only system calls that are allowed between fork and exec.
        unsafe {
            command.pre_exec(move || {
                for fd in inherited {
                    fcntl_setfd(std::os::fd::BorrowedFd::borrow_raw(fd), FdFlags::empty())?;
                }
                setrlimit(Resource::Nofile, limit)?;
                Ok(())
            });
        }
        let process = command.spawn().map_err(|err| format!("cannot start {}: {err}", program.display()))?;
        let pid = Pid::from_child(&process);
        self.child = pidfd_open(pid, PidfdFlags::empty()).map_err(|err| format!("pidfd: {err}"))?;
        self.running = File::open(format!("/proc/{}/exe", process.id())).ok();
        self.control = control;
        self.process = Some(process);
        self.started = Instant::now();
        self.ready = false;
        self.restart_wanted = false;
        Ok(())
    }

    pub fn is_ready(&mut self) {
        self.ready = true;
        self.notice = None;
    }

    /// The socket has nothing more to say.
    pub fn hang_up(&mut self) {
        self.control = silence();
    }

    pub fn tell(&mut self, message: &ToCompositor, fd: Option<&OwnedFd>) {
        if let Err(err) = send(&self.control, &message.encode(), fd) {
            log(&format!("cannot reach ri3: {err}"));
        }
    }

    /// ri3 ended. Starts it again unless that was its wish.
    pub fn ended(&mut self) -> Result<Next, String> {
        let status = self.process.take().map(|mut p| p.wait()).transpose().map_err(|err| format!("wait: {err}"))?;
        let code = status.and_then(|s| s.code());
        // ri3 turns signals into exit codes, like shells do, to end without waiting for its core dump.
        let signal = status.and_then(|s| s.signal()).or(code.filter(|c| *c > 128).map(|c| c - 128));
        self.child = silence();
        if self.ready && self.restart_wanted {
            log("restarting ri3");
        } else if self.ready && code == Some(0) {
            return Ok(Next::Exit(ExitCode::SUCCESS));
        } else if self.ready {
            log(&format!("ri3 crashed ({}), starting it again", signal.map_or(format!("exit code {}", code.unwrap_or_default()), |s| format!("signal {s}"))));
            self.crashes.retain(|at| at.elapsed() < CRASH_WINDOW);
            self.crashes.push(Instant::now());
            self.notice = Some("ri3 crashed and was started again. Your apps are still running.");
            match self.crashes.len() {
                // The layout itself may be what it cannot take.
                3 => drop(self.state.set_len(0)),
                4 if self.proven.is_some() => self.fell_back = true,
                MAX_CRASHES.. => return Err("ri3 keeps crashing".into()),
                _ => {}
            }
        } else if self.proven.is_some() && !self.fell_back {
            log("the new version of ri3 does not start, going back to the previous one");
            self.fell_back = true;
            self.notice = Some("The new version of ri3 does not start, so the previous one goes on. Its log says why.");
            return self.start().map(|()| Next::Started);
        } else {
            return Ok(Next::Exit(ExitCode::from(code.filter(|c| *c != 0).unwrap_or(1) as u8)));
        }
        let worked = self.started.elapsed() >= PROVEN || self.proven.is_none();
        if let Some(running) = self.running.take_if(|_| worked && self.ready) {
            self.proven = Some(running);
        }
        if self.restart_wanted {
            // Somebody may have replaced the program by now.
            self.fell_back = false;
        }
        self.start().map(|()| Next::Started)
    }

    pub fn deadline(&self) -> Option<Instant> {
        (!self.ready && self.process.is_some()).then(|| self.started + START)
    }

    /// Ends a ri3 that does not get ready.
    pub fn check_deadline(&mut self, now: Instant) -> Result<(), String> {
        if self.deadline().is_some_and(|at| now >= at)
            && let Some(process) = &mut self.process
        {
            log("ri3 takes too long to start");
            let _ = process.kill();
            self.started = now;
        }
        Ok(())
    }

    /// Tells clients' GPUs that buffers ri3 will not give back anymore are free.
    pub fn signal(&self, points: &[(Rc<OwnedFd>, u64)]) {
        if points.is_empty() {
            return;
        }
        let Some(card) = Card::open() else { return log("no GPU to release buffers with") };
        for (timeline, point) in points {
            let result = card.fd_to_syncobj(timeline.as_fd(), false).and_then(|handle| {
                let result = card.syncobj_timeline_signal(&[handle], &[*point]);
                result.and(card.destroy_syncobj(handle))
            });
            if let Err(err) = result {
                log(&format!("cannot release a buffer: {err}"));
            }
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        if let Some(process) = &mut self.process {
            let _ = process.kill();
        }
        let _ = std::io::stderr().flush();
    }
}

/// Any GPU: timelines are the kernel's, not a driver's.
struct Card(File);

impl Card {
    fn open() -> Option<Card> {
        let nodes = std::fs::read_dir("/dev/dri").ok()?.filter_map(|entry| Some(entry.ok()?.path()));
        let mut nodes = nodes.filter(|path| path.to_string_lossy().contains("renderD"));
        nodes.find_map(|path| File::options().read(true).write(true).open(path).ok()).map(Card)
    }
}

impl AsFd for Card {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Card {}
impl drm::control::Device for Card {}
