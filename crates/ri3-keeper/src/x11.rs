//! X11 apps: the keeper runs Xwayland, so they survive a restart too, and only from the first X11 app on.
//!
//! Towards ri3, Xwayland is one more Wayland client. Besides, ri3 is its window manager, over a connection of
//! its own. That makes a restart harder than for other apps, for two reasons:
//! - The window manager puts every window into a frame, and frames go away with its connection, along with the
//!   windows in them. So the keeper holds on to that connection when ri3 ends, takes the windows out first and
//!   closes it then ([`Xwayland::release_windows`]).
//! - A new window manager only hears of windows that appear from then on. The keeper lets the old ones appear
//!   again ([`Xwayland::present_windows`]).
//!
//! smithay only talks to an Xwayland it started itself. So ri3 does start one: a stand-in that hands its
//! connection over to the keeper ([`stand_in`]), which connects it with the real one.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::pipe::{PipeFlags, pipe_with};
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateNotifyEvent, CREATE_NOTIFY_EVENT, EventMask, MapState, Window, WindowClass,
};
use x11rb::rust_connection::{DefaultStream, PollMode, RustConnection, Stream};
use x11rb::utils::RawFdContainer;

use crate::control;

/// Seconds without X11 apps after which Xwayland ends.
const LINGER: &str = "30";

/// The longest the X server may take to answer.
const PATIENCE: Duration = Duration::from_secs(2);

/// A wait for the X server longer than this is told to the hook of [`on_slow_wait`].
pub const SLOW: Duration = Duration::from_millis(100);

static SLOW_WAIT: OnceLock<fn(Duration, &'static str)> = OnceLock::new();

thread_local! {
    /// What a wait of this thread is for, see [`asking`].
    static ASKING: Cell<&'static str> = const { Cell::new("an X11 request") };
}

/// From now on `hook` hears of every wait of an [`Impatient`] connection for the X server that takes longer than
/// [`SLOW`]: how long, and what for (see [`asking`]). The program decides how to tell it; once per process.
pub fn on_slow_wait(hook: fn(Duration, &'static str)) {
    let _ = SLOW_WAIT.set(hook);
}

/// Names what this thread asks the X server until the guard goes away, for the hook of [`on_slow_wait`].
pub fn asking(what: &'static str) -> Asking {
    Asking(ASKING.replace(what))
}

/// See [`asking`].
pub struct Asking(&'static str);

impl Drop for Asking {
    fn drop(&mut self) {
        ASKING.set(self.0);
    }
}

/// A connection that gives up when the X server does not answer. It may be waiting for us, after all, or be gone
/// before it even took the connection.
pub struct Impatient(DefaultStream, OwnedFd);

impl Stream for Impatient {
    /// Only called when x11rb has to wait: for an answer that is not there yet, or for room to write. That costs two
    /// readings of the clock.
    fn poll(&self, mode: PollMode) -> io::Result<()> {
        let mut flags = PollFlags::empty();
        flags.set(PollFlags::IN, mode.readable());
        flags.set(PollFlags::OUT, mode.writable());
        let timeout = Timespec { tv_sec: PATIENCE.as_secs() as i64, tv_nsec: 0 };
        let started = Instant::now();
        let ready = poll(&mut [PollFd::new(&self.1, flags)], Some(&timeout));
        let waited = started.elapsed();
        if waited > SLOW
            && let Some(hook) = SLOW_WAIT.get()
        {
            hook(waited, ASKING.get());
        }
        match ready? {
            0 => Err(io::ErrorKind::TimedOut.into()),
            _ => Ok(()),
        }
    }

    fn read(&self, buffer: &mut [u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.0.read(buffer, fds)
    }

    fn write(&self, buffer: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.0.write(buffer, fds)
    }
}

impl AsFd for Impatient {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.1.as_fd()
    }
}

/// Connects to the X server of a display like any app.
pub fn connect(display: u32) -> Result<RustConnection<Impatient>, Failure> {
    let socket = UnixStream::connect(socket_path(display))?;
    let watched = OwnedFd::from(socket.try_clone()?);
    let stream = Impatient(DefaultStream::from_unix_stream(socket)?.0, watched);
    Ok(RustConnection::connect_to_stream(stream, 0)?)
}

pub struct X11 {
    pub display: u32,
    /// What X11 apps connect to, as a file and by name.
    pub listeners: Vec<UnixListener>,
    /// Where stand-ins find the keeper: a directory with a program called `Xwayland` and a socket.
    pub directory: PathBuf,
    pub stand_ins: UnixListener,
    pub server: Option<Xwayland>,
}

/// A running Xwayland.
pub struct Xwayland {
    process: Child,
    /// Readable once it ended.
    pub ended: OwnedFd,
    /// Its connection among the keeper's clients.
    pub client: u64,
    /// Says when it takes connections; gone after that.
    pub starting: Option<File>,
    /// The connection it was started with for the window manager.
    first_manager: Option<UnixStream>,
    /// The window manager's connection, which ri3 uses.
    manager: Option<UnixStream>,
    /// Windows to show again after a restart.
    windows: Vec<Window>,
}

pub type Failure = Box<dyn std::error::Error>;

fn socket_path(display: u32) -> PathBuf {
    format!("/tmp/.X11-unix/X{display}").into()
}

fn lock_path(display: u32) -> PathBuf {
    format!("/tmp/.X{display}-lock").into()
}

/// Takes a display number the way all X servers do: with a file holding our process id.
fn lock(display: u32) -> io::Result<()> {
    let path = lock_path(display);
    if let Ok(text) = std::fs::read_to_string(&path) {
        let alive = text.trim().parse::<u32>().is_ok_and(|pid| Path::new(&format!("/proc/{pid}")).exists());
        if alive {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        std::fs::remove_file(&path)?;
    }
    let mut file = File::options().write(true).create_new(true).open(&path)?;
    writeln!(file, "{:>10}", std::process::id())
}

impl X11 {
    pub fn new() -> io::Result<X11> {
        let sockets = Path::new("/tmp/.X11-unix");
        if !sockets.exists() && std::fs::create_dir(sockets).is_ok() {
            let _ = std::fs::set_permissions(sockets, std::os::unix::fs::PermissionsExt::from_mode(0o1777));
        }
        for display in 0..33 {
            if lock(display).is_err() {
                continue;
            }
            let path = socket_path(display);
            let _ = std::fs::remove_file(&path);
            let name = SocketAddr::from_abstract_name(path.as_os_str().as_encoded_bytes())?;
            let listeners = (|| Ok::<_, io::Error>(vec![UnixListener::bind(&path)?, UnixListener::bind_addr(&name)?]))();
            match listeners {
                Ok(listeners) => {
                    let directory = stand_in_directory()?;
                    let stand_ins = UnixListener::bind(directory.join("socket"))?;
                    return Ok(X11 { display, listeners, directory, stand_ins, server: None });
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_file(lock_path(display));
                }
            }
        }
        Err(io::Error::other("all displays from :0 to :32 are taken"))
    }

    /// Starts Xwayland, as client number `client`. Returns its Wayland connection.
    pub fn start(&mut self, client: u64) -> io::Result<OwnedFd> {
        let (wayland, theirs) = UnixStream::pair()?;
        wayland.set_nonblocking(true)?;
        let (manager, manager_theirs) = UnixStream::pair()?;
        let (starting, started) = pipe_with(PipeFlags::CLOEXEC)?;

        let mut command = Command::new("Xwayland");
        command.arg(format!(":{}", self.display)).args(["-rootless", "-terminate", LINGER]);
        command.arg("-wm").arg(manager_theirs.as_raw_fd().to_string());
        command.arg("-displayfd").arg(started.as_raw_fd().to_string());
        for listener in &self.listeners {
            command.arg("-listenfd").arg(listener.as_raw_fd().to_string());
        }
        command.env("WAYLAND_SOCKET", theirs.as_raw_fd().to_string()).stdin(Stdio::null()).stdout(Stdio::null());
        let mut inherited = vec![theirs.as_raw_fd(), manager_theirs.as_raw_fd(), started.as_raw_fd()];
        inherited.extend(self.listeners.iter().map(AsRawFd::as_raw_fd));
        // Safety: only system calls that are allowed between fork and exec, on descriptors that stay open.
        unsafe {
            command.pre_exec(move || {
                crate::control::unblock_sigchld()?;
                for fd in &inherited {
                    fcntl_setfd(BorrowedFd::borrow_raw(*fd), FdFlags::empty())?;
                }
                Ok(())
            });
        }
        let process = command.spawn()?;
        let ended = pidfd_open(Pid::from_child(&process), PidfdFlags::empty())?;
        self.server = Some(Xwayland {
            process,
            ended,
            client,
            starting: Some(starting.into()),
            first_manager: Some(manager),
            manager: None,
            windows: Vec::new(),
        });
        Ok(wayland.into())
    }

    /// Takes the connection a stand-in brings.
    pub fn accept_stand_in(&self) -> Option<OwnedFd> {
        let (socket, _) = self.stand_ins.accept().ok()?;
        control::receive(&socket).ok().flatten().and_then(|(_, fd)| fd)
    }

    /// Ends an Xwayland that does not work.
    pub fn stop(&mut self) {
        if let Some(server) = &mut self.server {
            let _ = server.process.kill();
        }
    }

    /// Forgets an Xwayland that ended, so the next X11 app starts another.
    pub fn clean_up(&mut self) {
        if let Some(mut server) = self.server.take() {
            let _ = server.process.wait();
        }
    }

    /// Connects the window manager. Returns ri3's end.
    pub fn connect_manager(&mut self) -> Result<OwnedFd, Failure> {
        let display = self.display;
        let server = self.server.as_mut().ok_or(io::Error::from(io::ErrorKind::NotConnected))?;
        let stream = match server.first_manager.take() {
            Some(stream) => stream,
            None => {
                let stream = UnixStream::connect(socket_path(display))?;
                // The X server takes connections in order: once this one works, it has the one for ri3 too.
                let _asking = asking("a connection for the next window manager");
                drop(connect(display)?);
                stream
            }
        };
        let ours = stream.try_clone()?;
        server.manager = Some(ours);
        Ok(stream.into())
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        if let Some(server) = &mut self.server {
            let _ = server.process.kill();
            let _ = server.process.wait();
        }
        let _ = std::fs::remove_file(socket_path(self.display));
        let _ = std::fs::remove_file(lock_path(self.display));
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

impl Xwayland {
    /// Reads whether it is ready for connections. `false` if it never will be.
    pub fn check_started(&mut self) -> bool {
        let Some(mut pipe) = self.starting.take() else { return false };
        let mut text = [0; 16];
        match pipe.read(&mut text) {
            // The display number and a line end, which may come separately.
            Ok(n @ 1..) if !text[..n].contains(&b'\n') => {
                self.starting = Some(pipe);
                true
            }
            Ok(n) => n > 0,
            Err(_) => false,
        }
    }

    pub fn has_manager(&self) -> bool {
        self.manager.is_some()
    }

    pub fn is_ready(&self) -> bool {
        self.starting.is_none()
    }

    /// The window manager is gone: saves the windows from its frames and hides them until there is another.
    pub fn release_windows(&mut self, display: u32) -> Result<(), Failure> {
        let Some(manager) = self.manager.take() else { return Ok(()) };
        let _asking = asking("taking the windows out of the frames of the window manager that ended");
        let x = connect(display)?;
        let root = x.setup().roots[0].root;
        let list = x.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom;
        let managed = x.get_property(false, root, list, AtomEnum::WINDOW, 0, u32::MAX)?.reply()?;
        self.windows.clear();
        for window in managed.value32().into_iter().flatten() {
            let Ok(position) = x.translate_coordinates(window, root, 0, 0)?.reply() else { continue };
            x.unmap_window(window)?;
            x.reparent_window(window, root, position.dst_x, position.dst_y)?;
            self.windows.push(window);
        }
        // Menus and tooltips would stay without anybody to show them.
        for window in x.query_tree(root)?.reply()?.children {
            let Ok(attributes) = x.get_window_attributes(window)?.reply() else { continue };
            if attributes.override_redirect && attributes.map_state == MapState::VIEWABLE {
                x.unmap_window(window)?;
            }
        }
        // The answer means all of this is done.
        x.get_input_focus()?.reply()?;
        drop(manager);
        Ok(())
    }

    /// Lets a new window manager know about the windows there are.
    pub fn present_windows(&mut self, display: u32) -> Result<(), Failure> {
        if self.windows.is_empty() {
            return Ok(());
        }
        let _asking = asking("showing the windows to the new window manager");
        let x = connect(display)?;
        let root = x.setup().roots[0].root;
        for window in x.query_tree(root)?.reply()?.children {
            let (attributes, geometry) = (x.get_window_attributes(window)?, x.get_geometry(window)?);
            let (Ok(attributes), Ok(geometry)) = (attributes.reply(), geometry.reply()) else { continue };
            if attributes.class != WindowClass::INPUT_OUTPUT {
                continue;
            }
            let event = CreateNotifyEvent {
                response_type: CREATE_NOTIFY_EVENT,
                sequence: 0,
                parent: root,
                window,
                x: geometry.x,
                y: geometry.y,
                width: geometry.width,
                height: geometry.height,
                border_width: geometry.border_width,
                override_redirect: attributes.override_redirect,
            };
            x.send_event(false, root, EventMask::SUBSTRUCTURE_NOTIFY, event)?;
        }
        for window in self.windows.drain(..) {
            x.map_window(window)?;
        }
        x.get_input_focus()?.reply()?;
        Ok(())
    }
}

/// A directory of our own with this program as `Xwayland`.
fn stand_in_directory() -> io::Result<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let directory = runtime.join("ri3").join(format!("xwayland.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory)?;
    std::os::unix::fs::symlink(std::env::current_exe()?, directory.join("Xwayland"))?;
    Ok(directory)
}

/// This program as started by smithay instead of Xwayland: passes the Wayland connection on and ends.
pub fn stand_in() -> io::Result<()> {
    let number = |text: Option<String>| text.and_then(|t| t.parse::<i32>().ok()).ok_or(io::ErrorKind::InvalidInput);
    let directory = std::env::var_os("PATH").map(PathBuf::from).unwrap_or_default();
    // Safety: both were opened for this process and nobody else uses them.
    let wayland = unsafe { OwnedFd::from_raw_fd(number(std::env::var("WAYLAND_SOCKET").ok())?) };
    let display = std::env::args().skip_while(|a| a != "-displayfd").nth(1);
    let mut ready = unsafe { File::from_raw_fd(number(display)?) };
    let keeper = UnixStream::connect(directory.join("socket"))?;
    control::send(keeper.as_fd(), "xwayland", Some(&wayland))?;
    ready.write_all(b"0\n")
}
