//! `ri3-session`: runs ri3 so that it can be restarted, replaced by a new version or crash while the apps stay.
//! Takes the same arguments as ri3 and passes them on. See the library for how it works.

mod listener;
mod poller;
mod seat;
mod supervisor;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ri3_keeper::control::{self, FromSeat, ToCompositor, ToKeeper, ToSeat};
use ri3_keeper::relay::{Client, Closed};
use ri3_keeper::x11::{self, X11, Xwayland};

use crate::listener::Listener;
use crate::poller::Poller;
use crate::seat::SeatHolder;
use crate::supervisor::{Next, Supervisor};

/// How long windows may take to get their size back before they are shown without it.
const SIZES: Duration = Duration::from_secs(1);
/// How long to wait whether ri3 ends too, after it closed a client's connection.
const ABANDONED: Duration = Duration::from_secs(1);

/// pidfd signals exit, but a stopped process keeps every socket open and its watchdog stops too.
/// Install before spawning the first compositor so even a stop during startup is observed.
fn child_events() -> std::io::Result<OwnedFd> {
    // A handler would interrupt x11rb's poll when the child we just killed exits, making
    // a healthy Xwayland look hung. Consume SIGCHLD synchronously on the keeper's only thread.
    // Safety: the mask is initialized before use and signalfd returns a new descriptor.
    unsafe {
        let mut mask = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGCHLD);
        let fd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let events = OwnedFd::from_raw_fd(fd);
        let err = libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut());
        if err != 0 {
            return Err(std::io::Error::from_raw_os_error(err));
        }
        Ok(events)
    }
}

struct Session {
    child_events: Option<OwnedFd>,
    listener: Listener,
    x11: Option<X11>,
    supervisor: Supervisor,
    /// The seat, once a ri3 asked for it.
    seat: Option<SeatHolder>,
    /// By id, so that their sockets come to the poller in order.
    clients: BTreeMap<u64, Client>,
    last_id: u64,
    /// ri3 takes clients.
    ready: bool,
    /// ri3 has to be told once all windows are back.
    restoring: bool,
    /// Sandboxes' sockets (Flatpak's), see [`ri3_keeper::object::SandboxListener`].
    sandboxes: Vec<Sandboxed>,
    last_sandbox: u64,
    poller: Poller<Key, Source>,
    /// What `watch` tells the poller may have changed since the last wait: a descriptor came or went, or what it is
    /// watched for or what it means. Most turns pass messages of a client or two, which change nothing of that, and
    /// wait for what epoll has already ([`Poller::wait_again`]); debug builds check that (see `turn`).
    watch_changed: bool,
    /// Some client has a deadline (`restoring`, `abandoned`), else only the supervisor may have one.
    client_deadlines: bool,
    /// What happened in this turn; kept for the next one's.
    happened: Vec<Source>,
    /// The clients of this turn; kept for the next one's.
    client_ids: Vec<u64>,
}

/// A sandbox's socket the keeper listens on.
struct Sandboxed {
    id: u64,
    socket: std::os::unix::net::UnixListener,
    /// Hangs up when the sandbox wants no more clients there.
    close: std::os::fd::OwnedFd,
    sandbox: ri3_keeper::control::Sandbox,
}

impl Sandboxed {
    fn new(id: u64, listener: ri3_keeper::object::SandboxListener) -> Option<Sandboxed> {
        let owned = |fd: std::rc::Rc<std::os::fd::OwnedFd>| std::rc::Rc::try_unwrap(fd).or_else(|fd| fd.try_clone()).ok();
        let socket = std::os::unix::net::UnixListener::from(owned(listener.listen)?);
        socket.set_nonblocking(true).ok()?;
        Some(Sandboxed { id, socket, close: owned(listener.close)?, sandbox: listener.sandbox })
    }
}

pub fn log(text: &str) {
    ri3_keeper::log::stderr().line(format!("ri3-session: {text}\n").as_bytes());
}

fn main() -> ExitCode {
    if std::env::args_os().next().is_some_and(|name| name == "Xwayland") {
        return if x11::stand_in().is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    match run(arguments) {
        Ok(code) => code,
        Err(err) => {
            log(&err);
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: Vec<OsString>) -> Result<ExitCode, String> {
    // While the keeper waits for Xwayland it passes nothing on, to ri3 or the apps.
    x11::on_slow_wait(|waited, what| log(&format!("waited {waited:.0?} for Xwayland: {what}")));
    let listener = Listener::new().map_err(|err| format!("cannot listen for Wayland clients: {err}"))?;
    let x11 = if arguments.iter().any(|a| a == "--no-xwayland") {
        None
    } else {
        X11::new().inspect_err(|err| log(&format!("no X11 apps: {err}"))).ok()
    };
    let mut supervisor = Supervisor::new(arguments, &listener.name, x11.as_ref().map(|x| x.display))?;
    let child_events = child_events().inspect_err(|err| log(&format!("using periodic pings: {err}"))).ok();
    supervisor.start()?;
    let clients = BTreeMap::new();
    let poller = Poller::new().map_err(|err| format!("epoll: {err}"))?;
    let mut session = Session {
        child_events,
        listener,
        x11,
        supervisor,
        seat: None,
        clients,
        last_id: 0,
        ready: false,
        restoring: false,
        sandboxes: Vec::new(),
        last_sandbox: 0,
        poller,
        watch_changed: true,
        client_deadlines: false,
        happened: Vec::new(),
        client_ids: Vec::new(),
    };
    loop {
        if let Some(code) = session.turn()? {
            return Ok(code);
        }
    }
}

/// What happened: a file descriptor that can be read, written to or hung up, by what it belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Listener,
    Child,
    /// The running ri3: its messages, what it asks of the seat, its end.
    Control,
    /// Room for messages that wait for the running or the next ri3.
    ControlRoom,
    NextControlRoom,
    SeatRequest,
    Ended,
    /// The one that will replace it.
    NextControl,
    NextEnded,
    /// The seat's service.
    Seat,
    /// An X11 app wants to connect, which starts Xwayland.
    X11App,
    /// Xwayland is ready, or ended.
    XwaylandStarted,
    XwaylandEnded,
    /// ri3 made a place for Xwayland.
    StandIn,
    /// A client's socket, and our end of its connection to ri3.
    App(u64),
    Server(u64),
    /// An app connects through a sandbox's socket, or the sandbox closes it.
    Sandbox(u64),
    SandboxClosed(u64),
}

/// One file descriptor the keeper watches, for as long as it is open (see [`poller`]). In the order
/// [`Session::watch`] goes through them, which spares the poller sorting them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Listener,
    Child,
    /// A sandbox's socket (`false`) and what closes it (`true`), by the sandbox.
    Sandbox(u64, bool),
    /// Of a ri3 process, by its serial.
    Compositor(u64, Part),
    Seat,
    StandIn,
    /// Of an Xwayland, by its client.
    XwaylandEnded(u64),
    XwaylandStarted(u64),
    X11App(usize),
    /// A client's socket (0) and its connection to ri3 (by the number of the connection, from 1), by the client.
    Client(u64, u64),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Control,
    SeatRequest,
    Ended,
}

impl Session {
    /// Waits for something to happen and handles it. Returns the exit code at the end.
    fn turn(&mut self) -> Result<Option<ExitCode>, String> {
        debug_assert!(self.client_deadlines || !self.has_client_deadlines(), "a client's deadline is not looked at");
        let timeout = self.deadline().map(|at| at.saturating_duration_since(Instant::now()));
        let mut happened = std::mem::take(&mut self.happened);
        happened.clear();
        let unchanged = !std::mem::take(&mut self.watch_changed) && !self.poller.is_stale();
        let waited = if unchanged && !cfg!(debug_assertions) {
            self.poller.wait_again(timeout, &mut happened)
        } else {
            self.watch();
            // A turn that changes what is watched without saying so leaves a client (or ri3) unheard: the tests run
            // debug builds, which look.
            debug_assert!(!unchanged || self.poller.watches_the_same(), "what the keeper watches changed unnoticed");
            self.poller.wait(timeout, &mut happened)
        };
        waited.map_err(|err| format!("epoll: {err}"))?;
        let result = self.handle(&happened);
        self.happened = happened;
        result
    }

    /// Tells the poller what to wait for in this turn.
    fn watch(&mut self) {
        let poller = &mut self.poller;
        poller.watch(Key::Listener, self.listener.socket.as_fd(), true, false, (Source::Listener, None));
        if let Some(fd) = &self.child_events {
            poller.watch(Key::Child, fd.as_fd(), true, false, (Source::Child, None));
        }
        for sandboxed in &self.sandboxes {
            let id = sandboxed.id;
            poller.watch(Key::Sandbox(id, false), sandboxed.socket.as_fd(), true, false, (Source::Sandbox(id), None));
            poller.watch(Key::Sandbox(id, true), sandboxed.close.as_fd(), true, false, (Source::SandboxClosed(id), None));
        }
        // ri3's messages and room for those that wait for it, what it asks of the seat, its end.
        let compositors = [
            (&self.supervisor.running, true, Source::Control, Source::ControlRoom, Source::Ended),
            (&self.supervisor.next, false, Source::NextControl, Source::NextControlRoom, Source::NextEnded),
        ];
        for (compositor, is_running, messages, room, ended) in compositors {
            let Some(compositor) = compositor else { continue };
            let serial = compositor.serial;
            if let Some(control) = &compositor.control {
                let waiting = compositor.has_outbox();
                poller.watch(Key::Compositor(serial, Part::Control), control.as_fd(), true, waiting, (messages, waiting.then_some(room)));
            }
            if let Some(seat) = compositor.seat.as_ref().filter(|_| is_running) {
                poller.watch(Key::Compositor(serial, Part::SeatRequest), seat.as_fd(), true, false, (Source::SeatRequest, None));
            }
            poller.watch(Key::Compositor(serial, Part::Ended), compositor.ended.as_fd(), true, false, (ended, None));
        }
        if let Some(seat) = self.seat.as_mut().and_then(SeatHolder::fd) {
            poller.watch(Key::Seat, seat, true, false, (Source::Seat, None));
        }
        if let Some(x11) = &self.x11 {
            poller.watch(Key::StandIn, x11.stand_ins.as_fd(), true, false, (Source::StandIn, None));
            match &x11.server {
                Some(server) => {
                    let client = server.client;
                    poller.watch(Key::XwaylandEnded(client), server.ended.as_fd(), true, false, (Source::XwaylandEnded, None));
                    if let Some(pipe) = &server.starting {
                        poller.watch(Key::XwaylandStarted(client), pipe.as_fd(), true, false, (Source::XwaylandStarted, None));
                    }
                }
                None if self.ready => {
                    for (i, listener) in x11.listeners.iter().enumerate() {
                        poller.watch(Key::X11App(i), listener.as_fd(), true, false, (Source::X11App, None));
                    }
                }
                None => {}
            }
        }
        for client in self.clients.values() {
            let [(read, write), (read_server, write_server)] = client.interest();
            poller.watch(Key::Client(client.id, 0), client.socket.as_fd(), read, write, (Source::App(client.id), None));
            if let Some(server) = &client.server {
                let key = Key::Client(client.id, client.links);
                poller.watch(key, server.as_fd(), read_server, write_server, (Source::Server(client.id), None));
            }
        }
    }

    /// Handles what happened.
    fn handle(&mut self, happened: &[Source]) -> Result<Option<ExitCode>, String> {
        // Clients first: what ri3 told them before it ended still counts. Mostly one client's messages either way.
        let mut has_other = false;
        match happened {
            [Source::App(id)] => self.handle_client(*id, true, false),
            [Source::Server(id)] => self.handle_client(*id, false, true),
            [Source::App(a), Source::Server(b)] if a == b => self.handle_client(*a, true, true),
            [Source::Server(a), Source::App(b)] if a == b => self.handle_client(*a, true, true),
            _ => {
                let mut ids = std::mem::take(&mut self.client_ids);
                ids.clear();
                for s in happened {
                    match *s {
                        Source::App(id) | Source::Server(id) => ids.push(id),
                        _ => has_other = true,
                    }
                }
                ids.sort_unstable();
                ids.dedup();
                for &id in &ids {
                    let (client, server) = (happened.contains(&Source::App(id)), happened.contains(&Source::Server(id)));
                    self.handle_client(id, client, server);
                }
                self.client_ids = ids;
            }
        }
        // Anything else may change what is watched.
        if has_other {
            self.watch_changed = true;
            if happened.contains(&Source::Seat) {
                self.seat_news();
            }
            if happened.contains(&Source::SeatRequest) {
                self.seat_request();
            }
            if happened.contains(&Source::ControlRoom)
                && let Some(running) = &mut self.supervisor.running
            {
                running.flush();
            }
            if happened.contains(&Source::NextControlRoom)
                && let Some(next) = &mut self.supervisor.next
            {
                next.flush();
            }
            if happened.contains(&Source::Control) {
                self.control();
            }
            self.x11_events(happened);
            if happened.contains(&Source::Listener)
                && let Some((socket, pid)) = self.listener.accept()
            {
                self.last_id += 1;
                self.clients.insert(self.last_id, Client::new(self.last_id, pid, socket));
                if self.ready {
                    self.introduce(self.last_id);
                }
            }
            self.sandbox_events(happened);
            if happened.contains(&Source::Ended)
                && let Some(code) = self.compositor_ended()?
            {
                return Ok(Some(code));
            }
            if happened.contains(&Source::NextControl) {
                self.next_control();
            }
            if happened.contains(&Source::NextEnded) {
                self.supervisor.next_ended()?;
            }
            if happened.contains(&Source::Child) && let Some(fd) = &self.child_events {
                let _ = rustix::io::read(fd, &mut [0; size_of::<libc::signalfd_siginfo>()]);
                if let Some(running) = &mut self.supervisor.running {
                    running.check_stop();
                }
            }
            self.client_deadlines = self.has_client_deadlines();
        }
        self.check_deadlines();
        self.connect_window_manager();
        if self.restoring && self.ready && self.clients.values().all(|c| c.restoring.is_none()) {
            self.restoring = false;
            self.watch_changed = true;
            self.supervisor.tell(&ToCompositor::Restored, None);
        }
        Ok(None)
    }

    /// Moves a client's messages. What the keeper watches changes only if its sockets come or go, or what they are
    /// watched for, or the client makes a sandbox.
    fn handle_client(&mut self, id: u64, app: bool, server: bool) {
        let watched = |c: &Client| (c.interest(), c.server.is_some(), c.links);
        let waits = |c: &Client| c.restoring.is_some() || c.abandoned.is_some();
        let before = self.clients.get(&id).map(|c| (watched(c), waits(c)));
        self.with_client(id, |c| c.transfer(app, server));
        let Some(client) = self.clients.get_mut(&id) else {
            // It is gone.
            self.watch_changed = true;
            self.client_deadlines = self.has_client_deadlines();
            return;
        };
        let (now_watched, now_waits) = (watched(client), waits(client));
        let made = std::mem::take(&mut client.connection.sandboxes);
        self.watch_changed |= before.is_none_or(|(watched, _)| watched != now_watched) || !made.is_empty();
        for listener in made {
            self.last_sandbox += 1;
            self.sandboxes.extend(Sandboxed::new(self.last_sandbox, listener));
        }
        if now_waits {
            self.client_deadlines = true;
        } else if before.is_some_and(|(_, waited)| waited) {
            self.client_deadlines = self.has_client_deadlines();
        }
    }

    fn has_client_deadlines(&self) -> bool {
        self.clients.values().any(|c| c.restoring.is_some() || c.abandoned.is_some())
    }

    /// Apps that connect through sandboxes' sockets, and sockets that are closed.
    fn sandbox_events(&mut self, happened: &[Source]) {
        for source in happened {
            let Source::Sandbox(id) = *source else { continue };
            let Some(sandboxed) = self.sandboxes.iter().find(|s| s.id == id) else { continue };
            let Ok((socket, _)) = sandboxed.socket.accept() else { continue };
            if socket.set_nonblocking(true).is_err() {
                continue;
            }
            let pid = rustix::net::sockopt::socket_peercred(&socket).map(|c| c.pid.as_raw_nonzero().get()).unwrap_or(0);
            self.last_id += 1;
            let mut client = Client::new(self.last_id, pid, socket.into());
            client.sandbox = Some(sandboxed.sandbox.clone());
            self.clients.insert(self.last_id, client);
            if self.ready {
                self.introduce(self.last_id);
            }
        }
        for source in happened {
            if let Source::SandboxClosed(id) = *source {
                self.sandboxes.retain(|s| s.id != id);
            }
        }
    }

    /// Does something with a client, which may turn out to be gone.
    fn with_client(&mut self, id: u64, action: impl FnOnce(&mut Client) -> Result<(), Closed>) {
        let Some(client) = self.clients.get_mut(&id) else { return };
        let result = action(client);
        self.supervisor.signal(&std::mem::take(&mut client.connection.signals));
        if let Err(Closed(reason)) = result {
            if let Some(reason) = reason {
                log(&format!("client {id} (pid {}) disconnected: {reason}", client.pid));
            }
            self.clients.remove(&id);
        }
    }

    /// Connects a client to ri3.
    fn introduce(&mut self, id: u64) {
        if let Some(x11) = self.x11.as_ref().filter(|x| x.server.as_ref().is_some_and(|s| s.client == id)) {
            // ri3 starts a stand-in, which brings its end of the connection.
            let directory = x11.directory.display().to_string();
            return self.supervisor.tell(&ToCompositor::Xwayland { directory }, None);
        }
        let Some(client) = self.clients.get_mut(&id) else { return };
        match client.connect(Instant::now()) {
            Ok(end) => {
                let message = ToCompositor::Client { id, pid: client.pid, sandbox: client.sandbox.clone() };
                self.supervisor.tell(&message, Some(&end));
            }
            Err(Closed(reason)) => {
                self.clients.remove(&id);
                return reason.iter().for_each(|reason| log(&format!("cannot connect client {id} to ri3: {reason}")));
            }
        }
        self.with_client(id, Client::flush);
    }

    /// Messages from ri3.
    fn control(&mut self) {
        // At the end of the connection the child's exit tells the rest.
        let Some(running) = &mut self.supervisor.running else { return };
        let Some((text, _)) = running.control.as_ref().and_then(|c| control::receive(c).ok().flatten()) else {
            running.control = None;
            return;
        };
        match ToKeeper::decode(&text) {
            Some(ToKeeper::Ready) => {
                self.ready = true;
                self.supervisor.is_ready();
                let mut ids: Vec<u64> = self.clients.keys().copied().collect();
                ids.sort_unstable();
                for id in ids {
                    self.introduce(id);
                }
            }
            Some(ToKeeper::Restart) => self.supervisor.restart_wanted = true,
            Some(ToKeeper::ManagesX11) => self.with_xwayland(|display, server| server.present_windows(display)),
            Some(ToKeeper::Replace) => self.supervisor.start_next(),
            Some(ToKeeper::Alive) => running.alive(),
            Some(ToKeeper::Watching) => running.set_watched(self.child_events.is_some()),
            Some(ToKeeper::Unwatched) => running.set_watched(false),
            Some(ToKeeper::Busy) => running.probe(),
            Some(ToKeeper::Prepared) | None => {}
        }
    }

    /// Messages from the ri3 that gets ready.
    fn next_control(&mut self) {
        let Some(next) = &mut self.supervisor.next else { return };
        let Some((text, _)) = next.control.as_ref().and_then(|c| control::receive(c).ok().flatten()) else {
            next.control = None;
            return;
        };
        if ToKeeper::decode(&text) == Some(ToKeeper::Prepared) {
            // Its windows come back once it takes clients.
            self.restoring |= self.supervisor.next_is_prepared();
        }
    }

    /// ri3 wants something from the seat.
    fn seat_request(&mut self) {
        let Some(running) = &mut self.supervisor.running else { return };
        let Some((text, _)) = running.seat.as_ref().and_then(|s| control::receive(s).ok().flatten()) else {
            running.seat = None;
            return;
        };
        let Some(request) = ToSeat::decode(&text) else { return };
        if request == ToSeat::Take && self.seat.is_none() {
            match SeatHolder::new() {
                Ok(seat) => self.seat = Some(seat),
                Err(error) => return running.answer(&FromSeat::Failed { error }, None),
            }
        }
        let Some(seat) = &mut self.seat else { return };
        match request {
            ToSeat::Take => {
                let state = seat.state();
                running.answer(&state, None);
                self.supervisor.set_away(matches!(state, FromSeat::Taken { active: false, .. }));
            }
            ToSeat::Open { path } => match seat.open(&path) {
                Ok((id, device)) => running.answer(&FromSeat::Opened { id }, Some(device)),
                Err(error) => running.answer(&FromSeat::Failed { error }, None),
            },
            ToSeat::Close { id } => seat.close(id),
            ToSeat::SwitchTo { terminal } => seat.switch_to(terminal),
            ToSeat::Settled => seat.settled(),
        }
    }

    fn seat_news(&mut self) {
        let Some(seat) = &mut self.seat else { return };
        for news in seat.dispatch() {
            if let Some(running) = &self.supervisor.running {
                running.answer(&news, None);
            }
            self.supervisor.set_away(news == FromSeat::Paused);
        }
    }

    fn x11_events(&mut self, happened: &[Source]) {
        let Some(x11) = &mut self.x11 else { return };
        if happened.contains(&Source::XwaylandEnded) {
            let client = x11.server.as_ref().map(|s| s.client);
            x11.clean_up();
            self.clients.remove(&client.unwrap_or_default());
            return;
        }
        if happened.contains(&Source::X11App) && x11.server.is_none() {
            self.last_id += 1;
            match x11.start(self.last_id) {
                Ok(socket) => {
                    self.clients.insert(self.last_id, Client::new(self.last_id, 0, socket));
                    self.introduce(self.last_id);
                }
                Err(err) => {
                    log(&format!("cannot start Xwayland: {err}"));
                    self.x11 = None;
                }
            }
            return;
        }
        if happened.contains(&Source::StandIn)
            && let (Some(end), Some(server)) = (x11.accept_stand_in(), &x11.server)
        {
            let id = server.client;
            self.with_client(id, |client| {
                rustix::io::ioctl_fionbio(&end, true)?;
                client.attach(end, Instant::now())?;
                client.flush()
            });
        }
        let Some(server) = self.x11.as_mut().and_then(|x| x.server.as_mut()) else { return };
        if happened.contains(&Source::XwaylandStarted) && !server.check_started() {
            log("Xwayland did not start");
        }
    }

    /// Gives ri3 the window manager's connection as soon as both it and Xwayland are there.
    fn connect_window_manager(&mut self) {
        let Some(x11) = &mut self.x11 else { return };
        let Some(server) = x11.server.as_ref().filter(|s| s.is_ready() && !s.has_manager()) else { return };
        // While ri3 talks to the X server it answers nobody else, so Xwayland must not be waiting for it.
        let is_free = |c: &Client| c.server.is_some() && c.connection.is_live() && !c.connection.awaits_answer();
        let connected = self.clients.get(&server.client).is_some_and(is_free);
        if !connected || !self.ready {
            return;
        }
        self.watch_changed = true;
        match x11.connect_manager() {
            Ok(end) => self.supervisor.tell(&ToCompositor::WindowManager, Some(&end)),
            Err(err) => {
                log(&format!("cannot connect ri3 to Xwayland: {err}"));
                x11.stop();
            }
        }
    }

    fn with_xwayland(&mut self, action: impl FnOnce(u32, &mut Xwayland) -> Result<(), x11::Failure>) {
        let Some(x11) = &mut self.x11 else { return };
        let Some(server) = &mut x11.server else { return };
        if let Err(err) = action(x11.display, server) {
            log(&format!("Xwayland: {err}"));
        }
    }

    fn compositor_ended(&mut self) -> Result<Option<ExitCode>, String> {
        self.with_xwayland(|display, server| server.release_windows(display));
        if let Some(seat) = &mut self.seat {
            seat.compositor_ended();
        }
        let next = self.supervisor.ended()?;
        self.ready = false;
        for id in self.clients.keys().copied().collect::<Vec<_>>() {
            self.with_client(id, Client::disconnect);
        }
        match next {
            Next::Exit(code) => Ok(Some(code)),
            Next::Started | Next::TakesOver => {
                self.restoring = true;
                Ok(None)
            }
            Next::Soon => Ok(None),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let supervisor = self.supervisor.deadline();
        if !self.client_deadlines {
            return supervisor;
        }
        let clients = self.clients.values().flat_map(|c| {
            [c.restoring.map(|since| since + SIZES), c.abandoned.filter(|_| self.ready).map(|since| since + ABANDONED)]
        });
        clients.flatten().chain(supervisor).min()
    }

    fn check_deadlines(&mut self) {
        if !self.client_deadlines && self.supervisor.deadline().is_none() {
            return;
        }
        let now = Instant::now();
        if self.client_deadlines {
            let is_over = |since: Option<Instant>, limit: Duration| since.is_some_and(|since| now >= since + limit);
            let ready = self.ready;
            let due = |c: &&Client| is_over(c.restoring, SIZES) || (ready && is_over(c.abandoned, ABANDONED));
            let due: Vec<u64> = self.clients.values().filter(due).map(|c| c.id).collect();
            self.watch_changed |= !due.is_empty();
            for id in due {
                let client = &self.clients[&id];
                if is_over(client.restoring, SIZES) {
                    self.with_client(id, Client::stop_waiting);
                    if let Some(client) = self.clients.get(&id).filter(|c| c.connection.late() > 0) {
                        let (late, pid) = (client.connection.late(), client.pid);
                        log(&format!("client {id} (pid {pid}): ri3 gave {late} of its windows no size within {SIZES:?} of the restart, they are shown once it does"));
                    }
                } else if self.ready && is_over(client.abandoned, ABANDONED) {
                    // ri3 goes on without this client.
                    self.clients.remove(&id);
                }
            }
            self.client_deadlines = self.has_client_deadlines();
        }
        // The supervisor may ping ri3 or end it.
        if self.supervisor.deadline().is_some_and(|at| now >= at) {
            self.watch_changed = true;
            self.supervisor.check_deadline(now);
            if self.supervisor.take_hung() {
                self.end_stuck_xwayland();
            }
        }
    }

    /// Ends Xwayland if it does not answer either, when ri3 was ended because it did not: the next ri3 would wait for it
    /// as well. The next X11 app starts a new one.
    fn end_stuck_xwayland(&mut self) {
        let Some(x11) = self.x11.as_mut().filter(|x| x.server.as_ref().is_some_and(|s| s.is_ready())) else { return };
        let _asking = x11::asking("whether it answers at all");
        let answers = x11::connect(x11.display).is_ok_and(|conn| {
            use x11rb::protocol::xproto::ConnectionExt as _;
            conn.get_input_focus().is_ok_and(|cookie| cookie.reply().is_ok())
        });
        if !answers {
            log("Xwayland does not answer either, ending it");
            x11.stop();
        }
    }
}
