//! A long turn (including a keyboard event, which the keeper cannot see) asks ri3-session to check
//! whether the main thread answers. SIGSTOP stops this thread too, so the keeper watches SIGCHLD.
//!
//! A way out when Xwayland stops answering. ri3 talks to Xwayland through smithay, which waits for Xwayland without a
//! time limit, and a stopped or hung Xwayland stopped all of ri3 with it: the keyboard, the screen, every Wayland app.
//!
//! A timer runs while the event loop is busy and is stopped before it sleeps, so it costs nothing at rest. A thread waits
//! for it. When a turn of the loop has gone on for 3 seconds, waiting for a file (as x11rb does for Xwayland), and
//! Xwayland does not answer a connection of the thread's own either, the thread ends Xwayland. ri3 goes on then; X11 apps
//! lose their windows, the session and its Wayland apps stay. Under ri3-session the next X11 app starts a new Xwayland.
//!
//! While the loop turns quickly (a mouse of 1000 Hz makes 1000 turns a second), the timer stays set across its short
//! sleeps instead of being set and stopped at each turn, two system calls each; when it fires, the thread looks at when
//! the turn going on began, sets it for that turn, or lets it be if the loop sleeps.

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ri3_keeper::control::{ToKeeper, send, send_now};
use rustix::time::{Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create, timerfd_settime};
use smithay::reexports::calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory};
use smithay::reexports::x11rb::protocol::xproto::ConnectionExt;

/// How long a turn of the event loop may take before the thread looks at what it waits for…
const BUSY: Duration = Duration::from_secs(3);
/// … and again after this, while it still is: it may have waited for something else first.
const AGAIN: Duration = Duration::from_secs(1);
const NO_DISPLAY: u32 = u32::MAX;
/// Sleeps shorter than this…
const QUICK: Duration = Duration::from_millis(50);
/// … this many times in a row leave the timer set (a change of the bar's clock takes three or four turns).
const QUICK_TURNS: u32 = 16;

/// The monotonic clock to a few milliseconds, which the kernel gives without reading the hardware clock: read twice at
/// every turn of the event loop.
fn now() -> Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // Safety: a plain system call (in the vDSO) that writes `time`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_COARSE, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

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

#[test]
fn the_timer_follows_the_turn_going_on() {
    let timer = timerfd_create(TimerfdClockId::Monotonic, TimerfdFlags::CLOEXEC).unwrap();
    let watchdog = Watchdog {
        timer,
        set: Mutex::new(false),
        turn: AtomicU64::new(0),
        busy: AtomicBool::new(false),
        began: AtomicU64::new(0),
        display: AtomicU32::new(NO_DISPLAY),
        ended: AtomicBool::new(false),
    };
    let is_set = || {
        let set = *watchdog.set.lock().unwrap();
        let spec = rustix::time::timerfd_gettime(&watchdog.timer).unwrap();
        assert_eq!(set, spec.it_value.tv_sec != 0 || spec.it_value.tv_nsec != 0);
        set
    };
    watchdog.begin(now());
    assert!(is_set());
    // Turning quickly: it stays set while the loop sleeps, and stopped when it fires then.
    watchdog.end(false);
    assert!(is_set());
    assert!(!watchdog.is_stuck());
    assert!(!is_set());
    // A turn that began just now is not stuck yet: set for when it would be.
    watchdog.begin(now());
    assert!(!watchdog.is_stuck());
    assert!(is_set());
    // One that began long enough ago is, and is looked at again.
    watchdog.begin(now() - BUSY);
    assert!(watchdog.is_stuck());
    assert!(is_set());
    // Sleeping after slow turns stops it.
    watchdog.end(true);
    assert!(!is_set());
}

/// What the event loop and the watching thread share.
pub struct Watchdog {
    /// Fires once, when the turn going on may have taken [`BUSY`].
    timer: OwnedFd,
    /// Whether it is set: changed by either thread, with the lock held.
    set: Mutex<bool>,
    /// Counts the turns of the event loop.
    turn: AtomicU64,
    /// The loop is in a turn, which began at this [`now`], in nanoseconds.
    busy: AtomicBool,
    began: AtomicU64,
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
        let watchdog = Arc::new(Watchdog {
            timer,
            set: Mutex::new(false),
            turn: AtomicU64::new(0),
            busy: AtomicBool::new(false),
            began: AtomicU64::new(0),
            display: AtomicU32::new(NO_DISPLAY),
            ended: AtomicBool::new(false),
        });
        let watching = watchdog.clone();
        let thread = std::thread::Builder::new().name("ri3-watchdog".into()).spawn(move || watching.watch(control));
        thread.inspect_err(|err| tracing::warn!(?err, "no event loop watchdog")).ok()?;
        Some(watchdog)
    }

    /// The source to put into the event loop: it sets the timer when the loop wakes up and stops it when it sleeps.
    pub fn heartbeat(self: &Arc<Self>) -> Heartbeat {
        Heartbeat { watchdog: self.clone(), slept: None, quick: 0 }
    }

    /// Looks after the Xwayland of this display from now on.
    pub fn watch_x11(&self, display: u32) {
        self.display.store(display, Ordering::Relaxed);
    }

    /// Whether Xwayland was ended since the last call.
    pub fn take_ended(&self) -> bool {
        self.ended.swap(false, Ordering::SeqCst)
    }

    /// Sets the timer to fire once at `at` (a [`now`]; at once if that has passed), or stops it.
    fn set_timer(&self, set: &mut bool, at: Option<Duration>) {
        let time = |d: Duration| Timespec { tv_sec: d.as_secs() as _, tv_nsec: d.subsec_nanos() as _ };
        // Zero would stop it.
        let after = at.map_or(Duration::ZERO, |at| at.saturating_sub(now()).max(Duration::from_nanos(1)));
        let spec = Itimerspec { it_interval: time(Duration::ZERO), it_value: time(after) };
        let _ = timerfd_settime(&self.timer, TimerfdTimerFlags::empty(), &spec);
        *set = at.is_some();
    }

    /// The event loop begins a turn.
    pub fn start_turn(&self) {
        self.begin(now());
    }

    fn begin(&self, now: Duration) {
        self.turn.fetch_add(1, Ordering::Relaxed);
        self.began.store(now.as_nanos() as u64, Ordering::Relaxed);
        self.busy.store(true, Ordering::SeqCst);
        let mut set = self.set.lock().unwrap_or_else(|e| e.into_inner());
        if !*set {
            self.set_timer(&mut set, Some(now + BUSY));
        }
    }

    /// The event loop is about to sleep; `stop`: the timer too.
    fn end(&self, stop: bool) {
        self.busy.store(false, Ordering::SeqCst);
        if stop {
            let mut set = self.set.lock().unwrap_or_else(|e| e.into_inner());
            if *set {
                self.set_timer(&mut set, None);
            }
        }
    }

    /// Whether the turn going on has taken [`BUSY`], after the timer fired. If not, sets it for when it would have, or
    /// for nothing while the loop sleeps; if so, for another look after [`AGAIN`].
    fn is_stuck(&self) -> bool {
        let mut set = self.set.lock().unwrap_or_else(|e| e.into_inner());
        if !self.busy.load(Ordering::SeqCst) {
            // It fired once, so it is stopped already, unless that read was of an earlier setting.
            self.set_timer(&mut set, None);
            return false;
        }
        let now = now();
        let due = Duration::from_nanos(self.began.load(Ordering::Relaxed)) + BUSY;
        if now < due {
            self.set_timer(&mut set, Some(due));
            return false;
        }
        self.set_timer(&mut set, Some(now + AGAIN));
        true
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
            if !self.is_stuck() {
                continue;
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
pub struct Heartbeat {
    watchdog: Arc<Watchdog>,
    /// When the loop last went to sleep (a [`now`]).
    slept: Option<Duration>,
    /// How many of its last sleeps in a row were short.
    quick: u32,
}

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
        self.watchdog.end(true);
        Ok(())
    }

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        self.slept = Some(now());
        self.watchdog.end(self.quick < QUICK_TURNS);
        Ok(None)
    }

    fn before_handle_events(&mut self, _: calloop::EventIterator<'_>) {
        let now = now();
        let quick = self.slept.is_some_and(|slept| now.saturating_sub(slept) < QUICK);
        self.quick = if quick { self.quick.saturating_add(1) } else { 0 };
        self.watchdog.begin(now);
    }
}
