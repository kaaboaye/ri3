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

use crate::listener::Listener;
use crate::supervisor::{Next, Supervisor};

/// How long windows may take to get their size back before they are shown without it.
const SIZES: Duration = Duration::from_secs(1);
/// How long to wait whether ri3 ends too, after it closed a client's connection.
const ABANDONED: Duration = Duration::from_secs(1);

struct Session {
    listener: Listener,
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
    let mut supervisor = Supervisor::new(arguments, &listener.name)?;
    supervisor.start()?;
    let mut session =
        Session { listener, supervisor, clients: HashMap::new(), last_id: 0, ready: false, restoring: false };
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
    Client(u64),
}

impl Session {
    /// Waits for something to happen and handles it. Returns the exit code at the end.
    fn turn(&mut self) -> Result<Option<ExitCode>, String> {
        let mut sources = vec![(Source::Listener, PollFlags::IN), (Source::Control, PollFlags::IN), (Source::Child, PollFlags::IN)];
        let mut fds: Vec<BorrowedFd<'_>> =
            vec![self.listener.socket.as_fd(), self.supervisor.control.as_fd(), self.supervisor.child.as_fd()];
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
        let Some(client) = self.clients.get_mut(&id) else { return };
        match client.connect(Instant::now()) {
            Ok(end) => self.supervisor.tell(&ToCompositor::Client { id, pid: client.pid }, Some(&end)),
            Err(err) => return log(&format!("cannot connect client {id} to ri3: {err}")),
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
            None => {}
        }
    }

    fn compositor_ended(&mut self) -> Result<Option<ExitCode>, String> {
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
