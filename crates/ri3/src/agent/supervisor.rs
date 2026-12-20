//! The first process of an agent session (`ri3 --agent-session NAME`).
//!
//! It makes the session's runtime directory and bus (see [`super::services`]), starts the ri3 the agent works in, and
//! ends everything in order: first the windows are closed, so apps finish like when the user closes them, then what is
//! left is asked to end, and whatever does not is killed. Processes that lose their parent become its children, so
//! nothing gets away. The same happens when the session's ri3 crashes, or the user's ri3 is gone.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ri3_ipc::client::Client;
use ri3_ipc::{MessageType, runtime_dir};
use serde_json::{Value, json};
use smithay::reexports::rustix::fs::{FlockOperation, flock};

use super::shared::Shared;
use super::{services, session_dir, session_state_dir, settings};

/// How long apps may take to end after their windows were closed, and then after they were asked to.
const CLOSING: Duration = Duration::from_secs(4);
const ENDING: Duration = Duration::from_secs(4);
/// How long the session's ri3 may take to answer.
const ANSWER: Duration = Duration::from_secs(1);
const TURN: Duration = Duration::from_millis(50);
/// The user's runtime directory is looked at again at most so often.
const SHARE_INTERVAL: Duration = Duration::from_millis(100);

/// Variables that lead to the user's session, or that make programs think they belong to it.
const USERS: [&str; 14] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "XAUTHORITY",
    ri3_ipc::SOCKET_ENV,
    ri3_ipc::RI3_SOCKET_ENV,
    ri3_ipc::GUIDE_ENV,
    "GNOME_KEYRING_CONTROL",
    "AT_SPI_BUS_ADDRESS",
    "NO_AT_BRIDGE",
    "SESSION_MANAGER",
    "DESKTOP_STARTUP_ID",
    "XDG_ACTIVATION_TOKEN",
    "RI3_AGENT_SESSION",
];

/// Runs the session called `name`, whose ri3 listens on `ipc_socket`, until it ends. Without `xwayland` (the user's ri3
/// has none) its ri3 has none either.
pub fn run(name: &str, ipc_socket: &Path, xwayland: bool) -> io::Result<()> {
    // Not `ri3`, which is the name of what it looks after.
    let _ = smithay::reexports::rustix::thread::set_name(c"ri3-supervisor");
    let signals = Signals::new()?;
    // Safety: sets an attribute of this process. Orphans become its children instead of somebody else's.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let dir = session_dir(name);
    let _lock = claim(&dir)?;
    // The directory of the user's that this process was started with.
    let users = runtime_dir().parent().map(PathBuf::from).unwrap_or_default();
    let shared = Shared::new(&users, &dir)?;
    let mut session =
        Session { signals, dir, ipc_socket: ipc_socket.into(), xwayland, bus: 0, ri3: 0, settings: None, ended: HashSet::new() };
    let result = session.start(name, &users, &shared);
    if result.is_ok() {
        session.look_after(&shared);
    }
    session.end();
    result
}

/// Makes the session's empty runtime directory, after whatever a killed one left in its place. It belongs to the session
/// as long as the returned file is open.
fn claim(dir: &Path) -> io::Result<File> {
    if !remove_dead(dir)? {
        return Err(io::Error::other(format!("{} belongs to a running session", dir.display())));
    }
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir.join("ri3"))?;
    let lock = File::create(lock_path(dir))?;
    flock(&lock, FlockOperation::NonBlockingLockExclusive)?;
    Ok(lock)
}

fn lock_path(dir: &Path) -> PathBuf {
    dir.join("ri3/lock")
}

/// Removes the runtime directory of a session that did not get to it. Returns whether nothing is there anymore.
fn remove_dead(dir: &Path) -> io::Result<bool> {
    if !dir.exists() {
        return Ok(true);
    }
    if let Ok(lock) = File::open(lock_path(dir))
        && flock(&lock, FlockOperation::NonBlockingLockExclusive).is_err()
    {
        return Ok(false);
    }
    remove(dir)?;
    Ok(true)
}

/// Removes what killed sessions left. The user's ri3 does that when it starts.
pub fn remove_dead_sessions() {
    let Ok(entries) = std::fs::read_dir(runtime_dir()) else { return };
    for entry in entries.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("session-")) {
        if let Err(err) = remove_dead(&entry.path()) {
            tracing::warn!(%err, dir = %entry.path().display(), "cannot remove what an agent session left");
        }
    }
}

struct Session {
    signals: Signals,
    dir: PathBuf,
    ipc_socket: PathBuf,
    xwayland: bool,
    /// Process ids.
    bus: i32,
    ri3: i32,
    /// Portal settings bridge to the session's bus, closed before stopping `bus`.
    settings: Option<settings::Bridge>,
    /// Those of children that ended.
    ended: HashSet<i32>,
}

impl Session {
    fn start(&mut self, name: &str, users: &Path, shared: &Shared) -> io::Result<()> {
        shared.update();
        services::prepare(&self.dir, &session_state_dir(name))?;
        // Where `ri3-agent` and programs without `$I3SOCK` look for it.
        let socket_name = self.ipc_socket.file_name().unwrap_or_default();
        symlink(&self.ipc_socket, self.dir.join("ri3").join(socket_name))?;
        symlink(&self.ipc_socket, self.dir.join(format!("ri3/ipc-socket.{}", std::process::id())))?;

        let parent = std::env::var_os("WAYLAND_DISPLAY").ok_or_else(|| io::Error::other("WAYLAND_DISPLAY is not set"))?;
        let address = services::address(&self.dir);
        let command = |program: &Path| {
            let mut command = Command::new(program);
            for name in USERS {
                command.env_remove(name);
            }
            command
                .env("XDG_RUNTIME_DIR", &self.dir)
                .env("DBUS_SESSION_BUS_ADDRESS", &address)
                .env("XDG_DESKTOP_PORTAL_DIR", services::portals(&self.dir))
                .env("XDG_CURRENT_DESKTOP", "ri3");
            end_with_parent(&mut command);
            command
        };

        let mut bus = command(Path::new("dbus-daemon"));
        bus.arg("--config-file").arg(services::bus_config(&self.dir)).args(["--nofork", "--nopidfile", "--print-address"]);
        let mut bus = bus.stdin(Stdio::null()).stdout(Stdio::piped()).spawn()?;
        self.bus = bus.id() as i32;
        // It says its address once it listens.
        let mut line = String::new();
        BufReader::new(bus.stdout.take().expect("piped")).read_line(&mut line)?;
        if line.is_empty() {
            return Err(io::Error::other("dbus-daemon does not start"));
        }
        if let Some(users_bus) = users_bus(users) {
            self.settings = Some(settings::share(users_bus, address.clone()));
        }

        let mut ri3 = command(&crate::program()?);
        ri3.args(["--agent", name, "--supervisor", &std::process::id().to_string(), "--ipc-socket"]).arg(&self.ipc_socket);
        ri3.env("WAYLAND_DISPLAY", parent);
        if !self.xwayland {
            ri3.arg("--no-xwayland");
        }
        self.ri3 = ri3.spawn()?.id() as i32;
        Ok(())
    }

    /// Until the session shall end, or its ri3 has ended.
    fn look_after(&mut self, shared: &Shared) {
        while !self.ended.contains(&self.ri3) {
            let happened = self.signals.wait(None, Some(shared.changes()));
            if happened.end {
                return;
            }
            self.reap();
            if happened.other {
                shared.update();
                // Whatever makes many changes makes them together.
                std::thread::sleep(SHARE_INTERVAL);
            }
        }
        tracing::warn!("the session's ri3 ended by itself");
    }

    /// Collects children that ended, adopted ones included.
    fn reap(&mut self) {
        loop {
            let mut status = 0;
            // Safety: only writes the status. Nothing else here waits for children.
            match unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) } {
                pid if pid > 0 => self.ended.insert(pid),
                _ => return,
            };
        }
    }

    /// Waits until `done`, looking after every change and a few times a second.
    fn wait_until(&mut self, limit: Duration, mut done: impl FnMut(&mut Session) -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            self.reap();
            if done(self) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            self.signals.wait(Some(TURN), None);
        }
    }

    /// Ends all there is and removes every trace.
    fn end(&mut self) {
        self.close_windows();
        self.end_apps();
        signal(self.ri3, libc::SIGTERM);
        let ri3 = self.ri3;
        self.wait_until(ANSWER, |session| ri3 == 0 || session.ended.contains(&ri3));
        self.settings.take();
        signal(self.bus, libc::SIGTERM);
        self.wait_until(ENDING, |_| {
            let left = descendants();
            left.iter().for_each(|process| signal(process.pid, libc::SIGKILL));
            left.is_empty()
        });
        let _ = std::fs::remove_file(&self.ipc_socket);
        remove_x11_display(self.ri3);
        if let Err(err) = remove(&self.dir) {
            tracing::warn!(%err, dir = %self.dir.display(), "cannot remove the session's directory");
        }
    }

    /// Closes all windows and gives the apps they belong to time to finish.
    fn close_windows(&mut self) {
        if self.ri3 == 0 || self.ended.contains(&self.ri3) {
            return;
        }
        let client = Client::connect(&self.ipc_socket);
        // Nobody else gets in anymore.
        let _ = std::fs::remove_file(&self.ipc_socket);
        let closed = client.and_then(|mut client| {
            client.set_timeout(ANSWER)?;
            client.request_json::<Value>(MessageType::Ri3Agent, json!({ "action": "close_windows" }).to_string().as_bytes())
        });
        match closed {
            Ok(reply) => {
                let pids = reply["pids"].as_array().into_iter().flatten().filter_map(Value::as_i64);
                let owners: Vec<i32> = pids.map(|pid| pid as i32).collect();
                self.wait_until(CLOSING, |_| !descendants().iter().any(|process| owners.contains(&process.pid)));
            }
            Err(err) => tracing::warn!(%err, "cannot close the session's windows"),
        }
    }

    /// Asks everything but the bus and ri3 to end: first what ri3 or the bus started, and then, round by round, what that
    /// leaves behind. An app's own processes are left to the app.
    fn end_apps(&mut self) {
        let mut asked = HashSet::new();
        let me = std::process::id() as i32;
        let (bus, ri3) = (self.bus, self.ri3);
        let done = self.wait_until(ENDING, |_| {
            let mut left = 0;
            for process in descendants() {
                let is_ours = [bus, ri3].contains(&process.pid) || (process.parent == ri3 && process.name == "Xwayland");
                if is_ours {
                    continue;
                }
                left += 1;
                if [me, bus, ri3].contains(&process.parent) && asked.insert(process.pid) {
                    signal(process.pid, libc::SIGTERM);
                }
            }
            left == 0
        });
        if !done {
            tracing::info!("killing programs of the session that do not end");
        }
    }
}

/// The address of the user's bus.
fn users_bus(runtime_dir: &Path) -> Option<String> {
    let socket = runtime_dir.join("bus");
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().filter(|address| !address.is_empty());
    address.or_else(|| socket.exists().then(|| services::bus_address(&socket)))
}

/// Signals this process waits for: those that ask it to end, and that a child ended.
struct Signals(OwnedFd);

impl Signals {
    fn new() -> io::Result<Signals> {
        // Safety: plain system calls on a set that lives on the stack. Programs started later must not inherit it, see [`end_with_parent`].
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGCHLD] {
                libc::sigaddset(&mut set, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(Signals(OwnedFd::from_raw_fd(fd))) }
        }
    }

    /// Waits for signals, and for `other` to be readable.
    fn wait(&self, timeout: Option<Duration>, other: Option<&OwnedFd>) -> Happened {
        let mut happened = Happened { end: false, other: false };
        let readable = |fd: &OwnedFd| libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let mut fds: Vec<libc::pollfd> = [Some(&self.0), other].into_iter().flatten().map(readable).collect();
        // Safety: `poll` gets the list with its length, `read` reads whole records into one that lives on the stack.
        unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout.map_or(-1, |t| t.as_millis() as i32));
            let mut info: libc::signalfd_siginfo = std::mem::zeroed();
            let size = size_of::<libc::signalfd_siginfo>();
            while libc::read(self.0.as_raw_fd(), (&raw mut info).cast(), size) == size as isize {
                happened.end |= info.ssi_signo != libc::SIGCHLD as u32;
            }
        }
        happened.other = fds.get(1).is_some_and(|fd| fd.revents != 0);
        happened
    }
}

struct Happened {
    /// This process was asked to end.
    end: bool,
    other: bool,
}

/// Makes the program end when this process does, even if that is killed, and gives it the signals that are blocked here.
fn end_with_parent(command: &mut Command) {
    // Safety: system calls that are allowed between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            Ok(())
        });
    }
}

fn signal(pid: i32, signal: i32) {
    if pid > 0 {
        // Safety: no memory involved. The process is a descendant, which keeps its id until this one has waited for it.
        unsafe { libc::kill(pid, signal) };
    }
}

struct Process {
    pid: i32,
    parent: i32,
    name: String,
}

/// A process from its `/proc/PID/stat`: `PID (NAME) STATE PARENT …`. Not if it has ended already.
fn parse_stat(stat: &str) -> Option<Process> {
    let (start, rest) = stat.rsplit_once(") ")?;
    let (pid, name) = start.split_once(" (")?;
    let mut fields = rest.split(' ');
    let state = fields.next()?;
    let parent = fields.next()?.parse().ok()?;
    (!matches!(state, "Z" | "X")).then(|| Process { pid: pid.parse().unwrap_or(0), parent, name: name.into() })
}

/// Everything this process started, directly or not.
fn descendants() -> Vec<Process> {
    let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let pids = entries.filter(|e| e.file_name().to_string_lossy().starts_with(|c: char| c.is_ascii_digit()));
    let stats = pids.filter_map(|e| std::fs::read_to_string(e.path().join("stat")).ok());
    below(std::process::id() as i32, stats.filter_map(|stat| parse_stat(&stat)).collect())
}

fn below(root: i32, mut others: Vec<Process>) -> Vec<Process> {
    let (mut found, mut parents) = (Vec::new(), vec![root]);
    while let Some(parent) = parents.pop() {
        let children: Vec<Process> = others.extract_if(.., |process| process.parent == parent).collect();
        parents.extend(children.iter().map(|process| process.pid));
        found.extend(children);
    }
    found
}

/// The X11 display's files, which a killed ri3 cannot remove.
fn remove_x11_display(ri3: i32) {
    for entry in std::fs::read_dir("/tmp").into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(display) = name.strip_prefix(".X").and_then(|n| n.strip_suffix("-lock")) else { continue };
        let owner = std::fs::read_to_string(entry.path()).ok().and_then(|text| text.trim().parse::<i32>().ok());
        if ri3 > 0 && owner == Some(ri3) {
            let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{display}"));
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Removes a directory, but nothing that an app mounted inside.
fn remove(dir: &Path) -> io::Result<()> {
    // The last ones first, as they may be inside of others.
    for mount in mounts_below(dir).into_iter().rev() {
        let _ = Command::new("fusermount3").args(["-u", "-z", "--"]).arg(mount).status();
    }
    remove_tree(dir, dir.symlink_metadata()?.dev())
}

/// What is mounted inside a directory.
pub fn mounts_below(dir: &Path) -> Vec<PathBuf> {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    mounts.lines().filter_map(mount_point).filter(|path| path.starts_with(dir) && path != dir).collect()
}

/// The path from a line of `mountinfo`, where some characters are written as `\` and three octal digits.
fn mount_point(line: &str) -> Option<PathBuf> {
    let path = line.split(' ').nth(4)?;
    Some(path.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\").into())
}

fn remove_tree(dir: &Path, device: u64) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let metadata = path.symlink_metadata()?;
        if !metadata.is_dir() {
            std::fs::remove_file(path)?;
        } else if metadata.dev() == device {
            remove_tree(&path, device)?;
        } else {
            return Err(io::Error::other(format!("something is mounted on {}", path.display())));
        }
    }
    std::fs::remove_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: i32, parent: i32) -> Process {
        Process { pid, parent, name: String::new() }
    }

    #[test]
    fn processes_are_read_from_proc() {
        let found = parse_stat("42 (a (b) c) S 7 42 42 0 -1").unwrap();
        assert_eq!((found.pid, found.parent, found.name.as_str()), (42, 7, "a (b) c"));
        assert!(parse_stat("42 (gone) Z 7 42 42 0 -1").is_none());
    }

    #[test]
    fn only_descendants_belong_to_the_session() {
        let all = vec![process(1, 0), process(2, 1), process(5, 4), process(3, 2), process(4, 3), process(6, 1)];
        let mut pids: Vec<i32> = below(3, all).iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, [4, 5]);
    }

    #[test]
    fn mount_points_are_unescaped() {
        let line = "98 30 0:52 / /run/user/1000/a\\040b rw,nosuid - fuse.portal portal rw";
        assert_eq!(mount_point(line).unwrap(), Path::new("/run/user/1000/a b"));
    }

    #[test]
    fn a_dead_sessions_directory_is_taken_over() {
        let dir = std::env::temp_dir().join(format!("ri3-claim-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("pulse")).unwrap();
        std::fs::write(dir.join("pulse/old"), "").unwrap();
        let outside = dir.with_extension("outside");
        std::fs::write(&outside, "keep").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        let lock = claim(&dir).unwrap();
        assert!(!dir.join("pulse").exists() && dir.join("ri3").exists());
        assert!(claim(&dir).is_err(), "a running session keeps its directory");
        drop(lock);
        assert!(remove_dead(&dir).unwrap());
        assert!(!dir.exists());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        std::fs::remove_file(outside).unwrap();
    }
}
