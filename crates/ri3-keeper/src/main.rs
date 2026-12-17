//! `ri3-session`: runs ri3 so that it can be restarted, replaced by a new version or crash while the apps stay.
//! Takes the same arguments as ri3 and passes them on. See the library for how it works.

mod listener;
mod supervisor;

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, poll};
use ri3_keeper::control::{self, ToCompositor, ToKeeper};
use ri3_keeper::relay::{Client, Closed};
use ri3_keeper::x11::{self, X11, Xwayland};

use crate::listener::Listener;
use crate::supervisor::{Next, Supervisor};

/// How long windows may take to get their size back before they are shown without it.
const SIZES: Duration = Duration::from_secs(1);
/// How long to wait whether ri3 ends too, after it closed a client's connection.
const ABANDONED: Duration = Duration::from_secs(1);

struct Session {
    listener: Listener,
    x11: Option<X11>,
    supervisor: Supervisor,
    clients: HashMap<u64, Client>,
    last_id: u64,
    /// ri3 takes clients.
    ready: bool,
    /// ri3 has to be told once all windows are back.
    restoring: bool,
}

pub fn log(text: &str) {
    eprintln!("ri3-session: {text}");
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
    let listener = Listener::new().map_err(|err| format!("cannot listen for Wayland clients: {err}"))?;
    let x11 = if arguments.iter().any(|a| a == "--no-xwayland") {
        None
    } else {
        X11::new().inspect_err(|err| log(&format!("no X11 apps: {err}"))).ok()
    };
    let mut supervisor = Supervisor::new(arguments, &listener.name, x11.as_ref().map(|x| x.display))?;
    supervisor.start()?;
    let mut session =
        Session { listener, x11, supervisor, clients: HashMap::new(), last_id: 0, ready: false, restoring: false };
    loop {
        if let Some(code) = session.turn()? {
            return Ok(code);
        }
    }
}

/// What a file descriptor in the poll list belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Listener,
    Control,
    Child,
    /// An X11 app wants to connect, which starts Xwayland.
    X11App,
    /// Xwayland is ready, or ended.
    XwaylandStarted,
    XwaylandEnded,
    /// ri3 made a place for Xwayland.
    StandIn,
    Client(u64),
}

impl Session {
    /// Waits for something to happen and handles it. Returns the exit code at the end.
    fn turn(&mut self) -> Result<Option<ExitCode>, String> {
        let mut sources = vec![(Source::Listener, PollFlags::IN), (Source::Control, PollFlags::IN), (Source::Child, PollFlags::IN)];
        let mut fds: Vec<BorrowedFd<'_>> =
            vec![self.listener.socket.as_fd(), self.supervisor.control.as_fd(), self.supervisor.child.as_fd()];
        if let Some(x11) = &self.x11 {
            let mut watch = |source, fd| {
                sources.push((source, PollFlags::IN));
                fds.push(fd);
            };
            watch(Source::StandIn, x11.stand_ins.as_fd());
            match &x11.server {
                Some(server) => {
                    watch(Source::XwaylandEnded, server.ended.as_fd());
                    server.starting.iter().for_each(|pipe| watch(Source::XwaylandStarted, pipe.as_fd()));
                }
                None if self.ready => x11.listeners.iter().for_each(|l| watch(Source::X11App, l.as_fd())),
                None => {}
            }
        }
        for client in self.clients.values() {
            let sockets = [Some(&client.socket), client.server.as_ref()];
            for (socket, (read, write)) in sockets.into_iter().zip(client.interest()) {
                let Some(socket) = socket else { continue };
                let mut flags = PollFlags::empty();
                flags.set(PollFlags::IN, read);
                flags.set(PollFlags::OUT, write);
                sources.push((Source::Client(client.id), flags));
                fds.push(socket.as_fd());
            }
        }
        let mut polled: Vec<PollFd<'_>> =
            fds.iter().zip(&sources).map(|(fd, (_, flags))| PollFd::from_borrowed_fd(*fd, *flags)).collect();
        let timeout = self.deadline().map(|at| at.saturating_duration_since(Instant::now()));
        let timeout = timeout.map(|t| Timespec { tv_sec: t.as_secs() as i64, tv_nsec: t.subsec_nanos().into() });
        match poll(&mut polled, timeout.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(format!("poll: {err}")),
        }
        let happened: Vec<Source> =
            polled.iter().zip(&sources).filter(|(p, _)| !p.revents().is_empty()).map(|(_, (source, _))| *source).collect();

        // Clients first: what ri3 told them before it ended still counts.
        let mut ids: Vec<u64> = happened.iter().filter_map(|s| if let Source::Client(id) = s { Some(*id) } else { None }).collect();
        ids.dedup();
        for id in ids {
            self.with_client(id, Client::transfer);
        }
        if happened.contains(&Source::Control) {
            self.control();
        }
        self.x11_events(&happened);
        if happened.contains(&Source::Listener)
            && let Some((socket, pid)) = self.listener.accept()
        {
            self.last_id += 1;
            self.clients.insert(self.last_id, Client::new(self.last_id, pid, socket));
            if self.ready {
                self.introduce(self.last_id);
            }
        }
        if happened.contains(&Source::Child)
            && let Some(code) = self.compositor_ended()?
        {
            return Ok(Some(code));
        }
        self.check_deadlines()?;
        self.connect_window_manager();
        if self.restoring && self.ready && self.clients.values().all(|c| c.restoring.is_none()) {
            self.restoring = false;
            self.supervisor.tell(&ToCompositor::Restored, None);
        }
        Ok(None)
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
            Ok(end) => self.supervisor.tell(&ToCompositor::Client { id, pid: client.pid }, Some(&end)),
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
        let Ok(Some((text, _))) = control::receive(&self.supervisor.control) else {
            self.supervisor.hang_up();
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
            None => {}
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
        let next = self.supervisor.ended()?;
        self.ready = false;
        for id in self.clients.keys().copied().collect::<Vec<_>>() {
            self.with_client(id, Client::disconnect);
        }
        match next {
            Next::Exit(code) => Ok(Some(code)),
            Next::Started => {
                self.restoring = true;
                Ok(None)
            }
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let clients = self.clients.values().flat_map(|c| {
            [c.restoring.map(|since| since + SIZES), c.abandoned.filter(|_| self.ready).map(|since| since + ABANDONED)]
        });
        clients.flatten().chain(self.supervisor.deadline()).min()
    }

    fn check_deadlines(&mut self) -> Result<(), String> {
        let now = Instant::now();
        let is_over = |since: Option<Instant>, limit: Duration| since.is_some_and(|since| now >= since + limit);
        for id in self.clients.keys().copied().collect::<Vec<_>>() {
            let client = &self.clients[&id];
            if is_over(client.restoring, SIZES) {
                self.with_client(id, Client::stop_waiting);
            } else if self.ready && is_over(client.abandoned, ABANDONED) {
                // ri3 goes on without this client.
                self.clients.remove(&id);
            }
        }
        self.supervisor.check_deadline(now)
    }
}

/// A descriptor that never gets readable, for when there is nothing to watch.
fn silence() -> OwnedFd {
    rustix::event::eventfd(0, EventfdFlags::CLOEXEC).expect("eventfd")
}
