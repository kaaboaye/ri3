//! Starts ri3, and starts it again: in a new version if there is one, in the one that worked if the new one does
//! not come up, and without the old layout if it keeps crashing.
//!
//! When ri3 asks to be replaced, it goes on until its successor has everything ready. Then it ends, and the successor
//! takes over. One that does not even get that far changes nothing for the user.

use std::collections::VecDeque;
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
use ri3_keeper::control::{
    DISPLAY_ENV, FORGETS_ENV, FromSeat, NOTICE_ENV, SEAT_ENV, SOCKET_ENV, STATE_ENV, TABLET_ENV, ToCompositor, WAIT_ENV,
    X11_ENV, send, send_now,
};
use rustix::io::Errno;
use rustix::fs::{MemfdFlags, memfd_create};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
use rustix::process::{Pid, PidfdFlags, Resource, Rlimit, WaitId, WaitIdOptions, getrlimit, pidfd_open, setrlimit, waitid};

use crate::log;

/// ri3 has to be ready for clients within this time.
const START: Duration = Duration::from_secs(20);
/// A ri3 that was asked to leave has to be gone within this time.
const LEAVE: Duration = Duration::from_secs(5);
/// A version that ran this long works.
const PROVEN: Duration = Duration::from_secs(30);
/// More crashes than this within [`CRASH_WINDOW`] are not going to stop.
const MAX_CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// Fallback for an older ri3 or a missing watchdog: ask after this much silence…
const PING: Duration = Duration::from_secs(5);
/// … and ended when it does not answer within this time: the apps are kept, and the next one shows them.
const HUNG: Duration = Duration::from_secs(10);

pub struct Supervisor {
    arguments: Vec<OsString>,
    display: String,
    x11_display: Option<u32>,
    /// ri3's layout, kept while it is away.
    state: File,
    pub running: Option<Compositor>,
    /// Gets ready to replace the running one.
    pub next: Option<Compositor>,
    /// ri3 is about to end and should be started again.
    pub restart_wanted: bool,
    /// When ri3 was asked to make room for the next one.
    leaving: Option<Instant>,
    /// Another virtual terminal is active. A ri3 that starts now waits for its own, however long that takes.
    away: bool,
    /// The program that worked, to go back to when a new version does not. The file may be gone by then.
    proven: Option<File>,
    /// The proven version runs because the new one failed.
    fell_back: bool,
    crashes: Vec<Instant>,
    /// For the user, shown by the next ri3.
    notice: Option<&'static str>,
    limit: Rlimit,
    /// The running ri3 was ended because it did not answer.
    hung: bool,
    /// … and the session has not looked after Xwayland since.
    hung_news: bool,
    /// How many ri3 processes were started.
    spawned: u64,
}

/// A ri3 process.
pub struct Compositor {
    /// Which one it is, of all that were started: its sockets may get the numbers of those of one before.
    pub serial: u64,
    process: Child,
    /// Our ends of the sockets to it. Closed once it has nothing more to say.
    pub control: Option<OwnedFd>,
    pub seat: Option<OwnedFd>,
    /// Readable once the process ended.
    pub ended: OwnedFd,
    program: Option<File>,
    /// When it was started or took over.
    since: Instant,
    /// It takes clients.
    pub ready: bool,
    /// It waits for its turn.
    prepared: bool,
    /// Messages that did not fit into its socket yet, in order: a ri3 that hangs must not stop the keeper too.
    outbox: VecDeque<(String, Option<OwnedFd>)>,
    /// It said it answers pings.
    answers: bool,
    /// Its watchdog reports long turns, and we hear about stops through SIGCHLD.
    watched: bool,
    /// When it was asked whether it is alive and has not answered yet.
    pinged: Option<Instant>,
    /// When it last said something.
    heard: Instant,
}

/// What happens after ri3 ended.
pub enum Next {
    Exit(ExitCode),
    Started,
    /// The next one is still getting ready.
    Soon,
    /// The next one goes on.
    TakesOver,
}

impl Compositor {
    fn tell(&mut self, message: &ToCompositor, fd: Option<&OwnedFd>) {
        let Some(control) = &self.control else { return };
        if self.outbox.is_empty() {
            match send_now(control, &message.encode(), fd) {
                Ok(()) => return,
                Err(Errno::AGAIN) => {}
                Err(err) => return log(&format!("cannot reach ri3: {err}")),
            }
        }
        match fd.map(|fd| fd.try_clone()).transpose() {
            Ok(fd) => self.outbox.push_back((message.encode(), fd)),
            Err(err) => log(&format!("cannot keep a message for ri3: {err}")),
        }
    }

    /// Whether messages wait for room in its socket.
    pub fn has_outbox(&self) -> bool {
        !self.outbox.is_empty()
    }

    /// Sends the messages that waited, as far as there is room now.
    pub fn flush(&mut self) {
        let Some(control) = &self.control else { return self.outbox.clear() };
        while let Some((text, fd)) = self.outbox.front() {
            match send_now(control, text, fd.as_ref()) {
                Ok(()) => drop(self.outbox.pop_front()),
                Err(Errno::AGAIN) => return,
                Err(err) => {
                    log(&format!("cannot reach ri3: {err}"));
                    return self.outbox.clear();
                }
            }
        }
    }

    /// A stop can race the initial handshake or an answer already in the socket. Leave it
    /// pending until we can ask a fresh question. Only pidfd's exit path may reap the child.
    pub fn check_stop(&mut self) {
        if !self.answers || !self.watched || self.pinged.is_some() {
            return;
        }
        let flags = WaitIdOptions::STOPPED | WaitIdOptions::NOHANG;
        match rustix::io::retry_on_intr(|| waitid(WaitId::PidFd(self.ended.as_fd()), flags)) {
            Ok(Some(status)) if status.stopped() => self.probe(),
            Err(_) => self.watched = false, // Fall back to periodic pings.
            _ => {}
        }
    }

    pub fn set_watched(&mut self, watched: bool) {
        self.watched = watched;
        self.check_stop();
    }

    /// Repeated reports of the same stall must not extend the deadline.
    pub fn probe(&mut self) {
        if self.answers && self.pinged.is_none() {
            self.pinged = Some(Instant::now());
            self.tell(&ToCompositor::Ping, None);
        }
    }

    /// It said that it is alive.
    pub fn alive(&mut self) {
        self.answers = true;
        self.pinged = None;
        self.heard = Instant::now();
        self.check_stop();
    }

    pub fn answer(&self, message: &FromSeat, fd: Option<&OwnedFd>) {
        if let Some(seat) = &self.seat
            && let Err(err) = send(seat, &message.encode(), fd)
        {
            log(&format!("cannot hand over a device: {err}"));
        }
    }

    fn is_starting(&self) -> bool {
        !self.ready && !self.prepared
    }

    fn kill(&mut self) {
        let _ = self.process.kill();
    }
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
            running: None,
            next: None,
            restart_wanted: false,
            leaving: None,
            away: false,
            proven: None,
            fell_back: false,
            crashes: Vec::new(),
            notice: None,
            limit,
            hung: false,
            hung_news: false,
            spawned: 0,
        })
    }

    pub fn start(&mut self) -> Result<(), String> {
        self.running = Some(self.spawn(false)?);
        self.restart_wanted = false;
        self.leaving = None;
        Ok(())
    }

    /// Starts the ri3 that will replace the running one.
    pub fn start_next(&mut self) {
        if self.next.is_some() {
            return;
        }
        // Somebody may have replaced the program by now.
        self.fell_back = false;
        match self.spawn(true) {
            Ok(next) => self.next = Some(next),
            Err(err) => {
                log(&err);
                self.tell(&ToCompositor::NoSuccessor, None);
            }
        }
    }

    /// `waits`: for the running ri3 to end.
    fn spawn(&mut self, waits: bool) -> Result<Compositor, String> {
        let pair = || {
            socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)
                .map_err(|err| format!("socketpair: {err}"))
        };
        let ((control, theirs), (seat, their_seat)) = (pair()?, pair()?);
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
            .env(SEAT_ENV, their_seat.as_raw_fd().to_string())
            .env(DISPLAY_ENV, &self.display)
            .env(FORGETS_ENV, "1")
            .env(TABLET_ENV, "1")
            .envs(waits.then_some((WAIT_ENV, "1")))
            .envs(self.x11_display.map(|display| (X11_ENV, display.to_string())))
            .envs(self.notice.map(|notice| (NOTICE_ENV, notice)));
        let inherited = [theirs.as_raw_fd(), their_seat.as_raw_fd(), self.state.as_raw_fd()];
        let limit = self.limit;
        // Safety: only system calls that are allowed between fork and exec.
        unsafe {
            command.pre_exec(move || {
                ri3_keeper::control::unblock_sigchld()?;
                for fd in inherited {
                    fcntl_setfd(std::os::fd::BorrowedFd::borrow_raw(fd), FdFlags::empty())?;
                }
                setrlimit(Resource::Nofile, limit)?;
                Ok(())
            });
        }
        let process = command.spawn().map_err(|err| format!("cannot start {}: {err}", program.display()))?;
        let ended = pidfd_open(Pid::from_child(&process), PidfdFlags::empty()).map_err(|err| format!("pidfd: {err}"))?;
        self.spawned += 1;
        Ok(Compositor {
            serial: self.spawned,
            program: File::open(format!("/proc/{}/exe", process.id())).ok(),
            process,
            control: Some(control),
            seat: Some(seat),
            ended,
            since: Instant::now(),
            ready: false,
            prepared: false,
            outbox: VecDeque::new(),
            answers: false,
            watched: false,
            pinged: None,
            heard: Instant::now(),
        })
    }

    pub fn is_ready(&mut self) {
        if let Some(running) = &mut self.running {
            running.ready = true;
        }
        self.notice = None;
    }

    pub fn tell(&mut self, message: &ToCompositor, fd: Option<&OwnedFd>) {
        if let Some(running) = &mut self.running {
            running.tell(message, fd);
        }
    }

    /// The next ri3 has everything ready. Returns whether it takes over now, because there is no other anymore.
    pub fn next_is_prepared(&mut self) -> bool {
        let Some(next) = &mut self.next else { return false };
        next.prepared = true;
        if self.running.is_none() {
            return self.take_over();
        }
        self.restart_wanted = true;
        self.leaving = Some(Instant::now());
        self.tell(&ToCompositor::Leave, None);
        false
    }

    /// Lets the next ri3 take over, if it is ready for that.
    fn take_over(&mut self) -> bool {
        let Some(mut next) = self.next.take_if(|next| next.prepared) else { return false };
        next.tell(&ToCompositor::TakeOver, None);
        next.since = Instant::now();
        self.running = Some(next);
        self.restart_wanted = false;
        self.leaving = None;
        true
    }

    /// The ri3 that should have been the next one ended.
    pub fn next_ended(&mut self) -> Result<(), String> {
        let Some(mut next) = self.next.take() else { return Ok(()) };
        let _ = next.process.wait();
        if self.running.is_none() {
            // The old one crashed meanwhile.
            return self.start();
        }
        if self.leaving.is_some() {
            // It was ready, so the old one is already ending.
            return Ok(());
        }
        log("the new version of ri3 does not start, the running one stays");
        self.tell(&ToCompositor::NoSuccessor, None);
        Ok(())
    }

    /// The user left for another virtual terminal, or is back.
    pub fn set_away(&mut self, away: bool) {
        if let Some(running) = self.running.as_mut().filter(|_| self.away && !away) {
            running.since = Instant::now();
            // Not asked while away: it starts anew.
            running.pinged = None;
            running.heard = Instant::now();
            // The compositor could have stopped while away.
            running.probe();
        }
        self.away = away;
    }

    /// ri3 ended. Starts it again unless that was its wish.
    pub fn ended(&mut self) -> Result<Next, String> {
        let Some(mut ended) = self.running.take() else { return Ok(Next::Soon) };
        let status = ended.process.wait().map(Some).map_err(|err| format!("wait: {err}"))?;
        let ready = ended.ready;
        let code = status.and_then(|s| s.code());
        // ri3 turns signals into exit codes, like shells do, to end without waiting for its core dump.
        let signal = status.and_then(|s| s.signal()).or(code.filter(|c| *c > 128).map(|c| c - 128));
        // Ended for not answering: like a crash.
        let hung = std::mem::take(&mut self.hung);
        if ready && self.restart_wanted {
            log("restarting ri3");
        } else if ready && code == Some(0) {
            return Ok(Next::Exit(ExitCode::SUCCESS));
        } else if ready {
            if hung {
                log("starting ri3 again, which did not answer");
                self.notice = Some("ri3 stopped answering and was started again. Your apps are still running.");
            } else {
                log(&format!("ri3 crashed ({}), starting it again", signal.map_or(format!("exit code {}", code.unwrap_or_default()), |s| format!("signal {s}"))));
                self.notice = Some("ri3 crashed and was started again. Your apps are still running.");
            }
            self.crashes.retain(|at| at.elapsed() < CRASH_WINDOW);
            self.crashes.push(Instant::now());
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
        let worked = ended.since.elapsed() >= PROVEN || self.proven.is_none();
        if let Some(program) = ended.program.take_if(|_| worked && ready) {
            self.proven = Some(program);
        }
        if self.next.is_some() {
            return Ok(if self.take_over() { Next::TakesOver } else { Next::Soon });
        }
        if self.restart_wanted {
            // Somebody may have replaced the program by now.
            self.fell_back = false;
        }
        self.start().map(|()| Next::Started)
    }

    pub fn deadline(&self) -> Option<Instant> {
        let running = self.running.iter().filter(|c| !c.ready && !self.away).map(|c| c.since + START);
        let next = self.next.iter().filter(|c| c.is_starting()).map(|c| c.since + START);
        running.chain(next).chain(self.leaving.map(|since| since + LEAVE)).chain(self.ping_deadline()).min()
    }

    /// When to ask the running ri3 whether it is alive, or to give up on its answer. Only one that said it answers, and
    /// not while it is replaced or the user is on another virtual terminal.
    fn ping_deadline(&self) -> Option<Instant> {
        if self.away || self.next.is_some() || self.leaving.is_some() {
            return None;
        }
        let running = self.running.as_ref().filter(|c| c.ready && c.answers && c.control.is_some())?;
        match running.pinged {
            Some(since) => Some(since + HUNG),
            None if running.watched => None,
            None => Some(running.heard + PING),
        }
    }

    /// Whether ri3 was ended because it did not answer, once.
    pub fn take_hung(&mut self) -> bool {
        std::mem::take(&mut self.hung_news)
    }

    /// Ends a ri3 that does not get ready, or does not end.
    pub fn check_deadline(&mut self, now: Instant) {
        if self.ping_deadline().is_some_and(|at| now >= at)
            && let Some(running) = &mut self.running
        {
            if running.pinged.is_none() {
                running.probe();
            } else if !self.hung {
                log(&format!("ri3 has not answered for {} seconds, ending it", HUNG.as_secs()));
                (self.hung, self.hung_news) = (true, true);
                running.kill();
            }
        }
        let away = self.away;
        if let Some(running) = self.running.as_mut().filter(|c| !c.ready && !away && now >= c.since + START) {
            log("ri3 takes too long to start");
            running.kill();
            running.since = now;
        }
        if let Some(next) = self.next.as_mut().filter(|c| c.is_starting() && now >= c.since + START) {
            log("the next ri3 takes too long to start");
            next.kill();
            next.since = now;
        }
        if self.leaving.take_if(|since| now >= *since + LEAVE).is_some()
            && let Some(running) = &mut self.running
        {
            log("ri3 does not make room for the next one");
            running.kill();
        }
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
        for compositor in self.running.iter_mut().chain(&mut self.next) {
            compositor.kill();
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
