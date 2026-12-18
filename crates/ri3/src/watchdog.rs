//! A long turn (including a keyboard event, which the keeper cannot see) asks ri3-session to check
//! whether the main thread answers. SIGSTOP stops this thread too, so the keeper watches SIGCHLD.
//!
//! A way out when Xwayland stops answering. ri3 talks to Xwayland through smithay, which waits for Xwayland without a
//! time limit, and a stopped or hung Xwayland stopped all of ri3 with it: the keyboard, the screen, every Wayland app.
//!
//! A timer runs while the event loop is busy and is stopped before it sleeps, so it costs nothing at rest. A thread waits
//! for it. When the loop has been busy for 3 seconds, waiting for a file (as x11rb does for Xwayland), and Xwayland does
//! not answer a connection of the thread's own either, the thread ends Xwayland. ri3 goes on then; X11 apps lose their
//! windows, the session and its Wayland apps stay. Under ri3-session the next X11 app starts a new Xwayland.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use ri3_keeper::control::{ToKeeper, send, send_now};
use rustix::time::{Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create, timerfd_settime};
use smithay::reexports::calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory};
use smithay::reexports::x11rb::protocol::xproto::ConnectionExt;

/// How long the event loop may be busy before the thread looks at what it waits for…
const BUSY: Duration = Duration::from_secs(3);
/// … and again after this, while it still is: it may have waited for something else first.
const AGAIN: Duration = Duration::from_secs(1);
const NO_DISPLAY: u32 = u32::MAX;

/// The thread itself announces both transitions, so even an early exit or panic restores pings.
struct Reporting(OwnedFd);

impl Reporting {
    fn start(socket: OwnedFd) -> Option<Self> {
        send_now(&socket, ToKeeper::Watching.encode(), None).ok()?;
        Some(Self(socket))
    }
}

impl Drop for Reporting {
    fn drop(&mut self) {
        let _ = rustix::io::retry_on_intr(|| send(&self.0, ToKeeper::Unwatched.encode(), None));
    }
}

#[test]
fn watchdog_exit_restores_pings() {
    let (sender, receiver) = std::os::unix::net::UnixDatagram::pair().unwrap();
    let message = || ri3_keeper::control::receive(&receiver).unwrap().unwrap().0;
    let reporting = Reporting::start(sender.into()).unwrap();
    assert_eq!(ToKeeper::decode(&message()), Some(ToKeeper::Watching));
    drop(reporting);
    assert_eq!(ToKeeper::decode(&message()), Some(ToKeeper::Unwatched));
}

/// What the event loop and the watching thread share.
pub struct Watchdog {
    timer: OwnedFd,
    /// Counts the turns of the event loop.
    turn: AtomicU64,
    /// The X11 display to look after.
    display: AtomicU32,
    /// Xwayland was ended and the user does not know yet.
    ended: AtomicBool,
}

impl Watchdog {
    /// Starts the thread. Without a timer there is no watchdog.
    pub fn start(keeper: Option<&crate::restart::Keeper>) -> Option<Arc<Watchdog>> {
        let timer = timerfd_create(TimerfdClockId::Monotonic, TimerfdFlags::CLOEXEC)
            .inspect_err(|err| tracing::warn!(?err, "no event loop watchdog"))
            .ok()?;
        // Even if there is no spare descriptor for the keeper, still watch Xwayland.
        let control = keeper.and_then(|k| k.watchdog_socket().inspect_err(|err| tracing::warn!(?err, "no watchdog socket")).ok());
        let watchdog =
            Arc::new(Watchdog { timer, turn: AtomicU64::new(0), display: AtomicU32::new(NO_DISPLAY), ended: AtomicBool::new(false) });
        let watching = watchdog.clone();
        let thread = std::thread::Builder::new().name("ri3-watchdog".into()).spawn(move || watching.watch(control));
        thread.inspect_err(|err| tracing::warn!(?err, "no event loop watchdog")).ok()?;
        Some(watchdog)
    }

    /// The source to put into the event loop: it sets the timer when the loop wakes up and stops it when it sleeps.
    pub fn heartbeat(self: &Arc<Self>) -> Heartbeat {
        Heartbeat(self.clone())
    }

    /// Looks after the Xwayland of this display from now on.
    pub fn watch_x11(&self, display: u32) {
        self.display.store(display, Ordering::Relaxed);
    }

    /// Whether Xwayland was ended since the last call.
    pub fn take_ended(&self) -> bool {
        self.ended.swap(false, Ordering::SeqCst)
    }

    /// Sets the timer to fire after `after` and then every [`AGAIN`], or stops it with zero.
    fn set_timer(&self, after: Duration) {
        let time = |d: Duration| Timespec { tv_sec: d.as_secs() as _, tv_nsec: d.subsec_nanos() as _ };
        let interval = if after.is_zero() { Duration::ZERO } else { AGAIN };
        let spec = Itimerspec { it_interval: time(interval), it_value: time(after) };
        let _ = timerfd_settime(&self.timer, TimerfdTimerFlags::empty(), &spec);
    }

    pub fn start_turn(&self) {
        self.turn.fetch_add(1, Ordering::Relaxed);
        self.set_timer(BUSY);
    }

    fn watch(&self, control: Option<OwnedFd>) {
        let control = control.and_then(Reporting::start);
        let mut buffer = [0; 8];
        loop {
            match rustix::io::read(&self.timer, &mut buffer) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => return,
            }
            if let Some(socket) = &control {
                // A full control socket must not stall the Xwayland watchdog. AGAIN retries.
                let _ = send_now(&socket.0, ToKeeper::Busy.encode(), None);
            }
            let turn = self.turn.load(Ordering::Relaxed);
            let x11 = self.display.load(Ordering::Relaxed);
            if x11 == NO_DISPLAY {
                continue;
            }
            let (waits, answers) = (waits_for_a_file(), answers(x11));
            tracing::debug!(waits, answers, "the event loop has been busy for a while");
            if !waits || answers {
                continue;
            }
            // The loop may have gone on meanwhile.
            if self.turn.load(Ordering::Relaxed) != turn {
                continue;
            }
            let processes = xwayland_processes(x11);
            tracing::error!(
                display = format!(":{x11}"),
                ?processes,
                "Xwayland does not answer and ri3 has waited for it for {} seconds: ending it. X11 apps lose their windows.",
                BUSY.as_secs()
            );
            self.display.store(NO_DISPLAY, Ordering::Relaxed);
            // Before the event loop goes on, which it does as soon as Xwayland is gone.
            self.ended.store(true, Ordering::SeqCst);
            for pid in processes {
                // Safety: a plain system call.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
}

/// Whether the main thread waits for a socket, as x11rb does for a reply or for room to write: not for the GPU, for example.
fn waits_for_a_file() -> bool {
    let Ok(text) = std::fs::read_to_string(format!("/proc/self/task/{}/syscall", std::process::id())) else {
        // Without the kernel's help Xwayland's answer has to do.
        return true;
    };
    let Some(number) = text.split(' ').next().and_then(|n| n.parse::<libc::c_long>().ok()) else { return true };
    #[cfg(target_arch = "x86_64")]
    let old = [libc::SYS_poll];
    #[cfg(not(target_arch = "x86_64"))]
    let old = [];
    let waiting = [libc::SYS_ppoll, libc::SYS_read, libc::SYS_write, libc::SYS_writev, libc::SYS_sendmsg, libc::SYS_recvmsg];
    old.contains(&number) || waiting.contains(&number)
}

/// Whether the X server of `display` answers a new connection within 2 seconds.
fn answers(display: u32) -> bool {
    ri3_keeper::x11::connect(display).is_ok_and(|conn| conn.get_input_focus().is_ok_and(|cookie| cookie.reply().is_ok()))
}

/// The Xwayland of `display`: a child of ri3, or of ri3-session.
fn xwayland_processes(display: u32) -> Vec<i32> {
    let argument = format!(":{display}");
    let processes = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let is_it = |pid: &i32| {
        let Ok(command) = std::fs::read(format!("/proc/{pid}/cmdline")) else { return false };
        let mut arguments = command.split(|byte| *byte == 0);
        arguments.next().is_some_and(|program| program.ends_with(b"Xwayland")) && arguments.any(|a| a == argument.as_bytes())
    };
    processes.filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok()).filter(is_it).collect()
}

/// See [`Watchdog::heartbeat`].
pub struct Heartbeat(Arc<Watchdog>);

impl EventSource for Heartbeat {
    type Event = ();
    type Metadata = ();
    type Ret = ();
    type Error = std::io::Error;

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn process_events<F>(&mut self, _: Readiness, _: Token, _: F) -> Result<PostAction, Self::Error> {
        Ok(PostAction::Continue)
    }

    fn register(&mut self, _: &mut Poll, _: &mut TokenFactory) -> calloop::Result<()> {
        Ok(())
    }

    fn reregister(&mut self, _: &mut Poll, _: &mut TokenFactory) -> calloop::Result<()> {
        Ok(())
    }

    fn unregister(&mut self, _: &mut Poll) -> calloop::Result<()> {
        self.0.set_timer(Duration::ZERO);
        Ok(())
    }

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        self.0.set_timer(Duration::ZERO);
        Ok(None)
    }

    fn before_handle_events(&mut self, _: calloop::EventIterator<'_>) {
        self.0.start_turn();
    }
}
