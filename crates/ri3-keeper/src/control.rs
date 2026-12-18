//! How the keeper and ri3 talk: short text messages over a socket ri3 inherits, some with a file descriptor.
//! Both sides ignore messages they do not know, because a running keeper is older than the ri3 it starts next.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};

/// Number of the inherited socket.
pub const SOCKET_ENV: &str = "RI3_KEEPER_FD";
/// Number of the inherited file that outlives ri3, for [`crate::state`].
pub const STATE_ENV: &str = "RI3_KEEPER_STATE_FD";
/// The number of the X11 display, if the keeper runs Xwayland.
pub const X11_ENV: &str = "RI3_KEEPER_X11";
/// Something the user should know about this start: that it follows a crash, for example.
pub const NOTICE_ENV: &str = "RI3_KEEPER_NOTICE";
/// The Wayland socket's name; the keeper listens on it.
pub const DISPLAY_ENV: &str = "RI3_KEEPER_DISPLAY";
/// Number of the inherited socket for [`ToSeat`] and [`FromSeat`]. Keepers that have it also understand
/// [`ToKeeper::Replace`].
pub const SEAT_ENV: &str = "RI3_KEEPER_SEAT_FD";
/// Set when another ri3 is still running: this one gets ready, says [`ToKeeper::Prepared`] and goes on with
/// [`ToCompositor::TakeOver`].
pub const WAIT_ENV: &str = "RI3_KEEPER_WAIT";
/// Set by keepers that leave monitors alone which were unplugged. Older ones bind them again for the apps, which ends
/// GTK ones, so ri3 does not restart under those after a monitor went away.
pub const FORGETS_ENV: &str = "RI3_KEEPER_FORGETS_OUTPUTS";
/// Set by keepers that send `removed` farewells for tablet objects and drop `set_cursor` on restart. Older ones keep
/// tablet objects alive across restarts, duplicating devices and leaving a stylus stuck down, so ri3 does not advertise
/// `zwp_tablet_manager_v2` under them.
pub const TABLET_ENV: &str = "RI3_KEEPER_TABLET_FAREWELLS";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToCompositor {
    /// A client, connected through the socket that comes along.
    Client {
        /// Stays the same when ri3 is restarted.
        id: u64,
        pid: i32,
        /// It came through a sandbox's socket (`wp_security_context_v1`). Older ri3s do not read this.
        sandbox: Option<Sandbox>,
    },
    /// All clients from before the restart have their windows back.
    Restored,
    /// Xwayland wants to connect. ri3 connects to `socket` in this directory and passes it an Xwayland Wayland fd
    /// (older ri3s run the stand-in `Xwayland` executable in the same directory).
    Xwayland { directory: String },
    /// Xwayland is ready for a window manager, on the connection that comes along.
    WindowManager,
    /// The next ri3 is ready: this one has to save its state and end.
    Leave,
    /// The ri3 that ran before is gone, and this one can go on from what it saved.
    TakeOver,
    /// The next ri3 did not start. This one stays.
    NoSuccessor,
    /// Asks a ri3 that said [`ToKeeper::Alive`] whether it still is.
    Ping,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToKeeper {
    /// Clients can come.
    Ready,
    /// ri3 ends and should be started again, in its current version.
    Restart,
    /// X11 windows are managed now.
    ManagesX11,
    /// The current version of ri3 should be started and take over once it is ready.
    Replace,
    /// Ready to take over.
    Prepared,
    /// The answer to [`ToCompositor::Ping`], and, once after `Ready`, that pings are answered. Older versions of ri3 do not
    /// answer and are not asked.
    Alive,
    /// The watchdog will report long event-loop turns. An older keeper ignores this and keeps pinging.
    Watching,
    /// The watchdog exited. Resume periodic pings.
    Unwatched,
    /// The event loop is still in the same turn after several seconds. Check whether it answers.
    Busy,
}

/// What ri3 asks the keeper, which holds the seat: the access to the GPUs and input devices. Answered in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToSeat {
    /// Answered with [`FromSeat::Taken`].
    Take,
    /// Opens a device. Answered with [`FromSeat::Opened`]. A GPU gets a new connection every time, an input device
    /// the one the previous ri3 had, with everything that was typed since.
    Open { path: String },
    /// Not answered.
    Close { id: u32 },
    /// Switches to another virtual terminal. Not answered.
    SwitchTo { terminal: i32 },
    /// The monitors show this ri3's picture: nothing of the previous one is needed anymore. Not answered.
    Settled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromSeat {
    Taken { active: bool, name: String },
    /// Comes with the device.
    Opened { id: u32 },
    /// Instead of one of the above.
    Failed { error: i32 },
    /// Another virtual terminal is active: the devices do not work until `Resumed`, and input devices have to be opened
    /// again then.
    Paused,
    Resumed,
}

/// What a sandbox (Flatpak) says about the apps that connect through its socket.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sandbox {
    pub engine: Option<String>,
    pub app_id: Option<String>,
    pub instance_id: Option<String>,
}

/// Separates the parts of a sandbox in a message; nothing in them contains it.
const SEPARATOR: char = '\u{1f}';

impl Sandbox {
    fn encode(&self) -> String {
        let part = |p: &Option<String>| p.as_deref().unwrap_or("").replace(SEPARATOR, "");
        format!("{}{SEPARATOR}{}{SEPARATOR}{}", part(&self.engine), part(&self.app_id), part(&self.instance_id))
    }

    fn decode(text: &str) -> Sandbox {
        let mut parts = text.split(SEPARATOR).map(|p| Some(p.to_string()).filter(|p| !p.is_empty()));
        Sandbox { engine: parts.next().flatten(), app_id: parts.next().flatten(), instance_id: parts.next().flatten() }
    }
}

impl ToCompositor {
    pub fn encode(&self) -> String {
        match self {
            ToCompositor::Client { id, pid, sandbox: None } => format!("client {id} {pid}"),
            ToCompositor::Client { id, pid, sandbox: Some(sandbox) } => format!("client {id} {pid} sandbox {}", sandbox.encode()),
            ToCompositor::Restored => "restored".into(),
            ToCompositor::Xwayland { directory } => format!("xwayland {directory}"),
            ToCompositor::WindowManager => "window-manager".into(),
            ToCompositor::Leave => "leave".into(),
            ToCompositor::TakeOver => "take-over".into(),
            ToCompositor::NoSuccessor => "no-successor".into(),
            ToCompositor::Ping => "ping".into(),
        }
    }

    pub fn decode(text: &str) -> Option<ToCompositor> {
        let mut words = text.split(' ');
        match words.next()? {
            "client" => {
                let (id, pid) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
                let sandbox = (words.next() == Some("sandbox")).then(|| Sandbox::decode(text.splitn(5, ' ').nth(4).unwrap_or("")));
                Some(ToCompositor::Client { id, pid, sandbox })
            }
            "restored" => Some(ToCompositor::Restored),
            "xwayland" => Some(ToCompositor::Xwayland { directory: text.split_once(' ')?.1.to_string() }),
            "window-manager" => Some(ToCompositor::WindowManager),
            "leave" => Some(ToCompositor::Leave),
            "take-over" => Some(ToCompositor::TakeOver),
            "no-successor" => Some(ToCompositor::NoSuccessor),
            "ping" => Some(ToCompositor::Ping),
            _ => None,
        }
    }
}

impl ToKeeper {
    pub fn encode(self) -> &'static str {
        match self {
            ToKeeper::Ready => "ready",
            ToKeeper::Restart => "restart",
            ToKeeper::ManagesX11 => "manages-x11",
            ToKeeper::Replace => "replace",
            ToKeeper::Prepared => "prepared",
            ToKeeper::Alive => "alive",
            ToKeeper::Watching => "watching",
            ToKeeper::Unwatched => "unwatched",
            ToKeeper::Busy => "busy",
        }
    }

    pub fn decode(text: &str) -> Option<ToKeeper> {
        match text {
            "ready" => Some(ToKeeper::Ready),
            "restart" => Some(ToKeeper::Restart),
            "manages-x11" => Some(ToKeeper::ManagesX11),
            "replace" => Some(ToKeeper::Replace),
            "prepared" => Some(ToKeeper::Prepared),
            "alive" => Some(ToKeeper::Alive),
            "watching" => Some(ToKeeper::Watching),
            "unwatched" => Some(ToKeeper::Unwatched),
            "busy" => Some(ToKeeper::Busy),
            _ => None,
        }
    }
}

impl ToSeat {
    pub fn encode(&self) -> String {
        match self {
            ToSeat::Take => "take".into(),
            ToSeat::Open { path } => format!("open {path}"),
            ToSeat::Close { id } => format!("close {id}"),
            ToSeat::SwitchTo { terminal } => format!("switch-to {terminal}"),
            ToSeat::Settled => "settled".into(),
        }
    }

    pub fn decode(text: &str) -> Option<ToSeat> {
        let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
        match word {
            "take" => Some(ToSeat::Take),
            "open" => Some(ToSeat::Open { path: rest.into() }),
            "close" => Some(ToSeat::Close { id: rest.parse().ok()? }),
            "switch-to" => Some(ToSeat::SwitchTo { terminal: rest.parse().ok()? }),
            "settled" => Some(ToSeat::Settled),
            _ => None,
        }
    }
}

impl FromSeat {
    pub fn encode(&self) -> String {
        match self {
            FromSeat::Taken { active, name } => format!("taken {active} {name}"),
            FromSeat::Opened { id } => format!("opened {id}"),
            FromSeat::Failed { error } => format!("failed {error}"),
            FromSeat::Paused => "paused".into(),
            FromSeat::Resumed => "resumed".into(),
        }
    }

    pub fn decode(text: &str) -> Option<FromSeat> {
        let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
        match word {
            "taken" => {
                let (active, name) = rest.split_once(' ')?;
                Some(FromSeat::Taken { active: active.parse().ok()?, name: name.into() })
            }
            "opened" => Some(FromSeat::Opened { id: rest.parse().ok()? }),
            "failed" => Some(FromSeat::Failed { error: rest.parse().ok()? }),
            "paused" => Some(FromSeat::Paused),
            "resumed" => Some(FromSeat::Resumed),
            _ => None,
        }
    }
}

/// Sends a message, and waits for room in the socket if there is none.
pub fn send(socket: impl AsFd, text: &str, fd: Option<&OwnedFd>) -> rustix::io::Result<()> {
    send_with(socket, text, fd, SendFlags::NOSIGNAL)
}

/// Sends a message if there is room for it now, else fails with `EAGAIN`.
pub fn send_now(socket: impl AsFd, text: &str, fd: Option<&OwnedFd>) -> rustix::io::Result<()> {
    send_with(socket, text, fd, SendFlags::NOSIGNAL | SendFlags::DONTWAIT)
}

fn send_with(socket: impl AsFd, text: &str, fd: Option<&OwnedFd>, flags: SendFlags) -> rustix::io::Result<()> {
    let fds = fd.map(|fd| [fd.as_fd()]);
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if let Some(fds) = &fds {
        ancillary.push(SendAncillaryMessage::ScmRights(fds));
    }
    sendmsg(socket, &[IoSlice::new(text.as_bytes())], &mut ancillary, flags)?;
    Ok(())
}

/// The next message and its file descriptor; `None` when the other side is gone.
pub fn receive(socket: impl AsFd) -> rustix::io::Result<Option<(String, Option<OwnedFd>)>> {
    let mut bytes = [0; 512];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let received = recvmsg(socket, &mut [IoSliceMut::new(&mut bytes)], &mut ancillary, RecvFlags::CMSG_CLOEXEC)?;
    if received.bytes == 0 {
        return Ok(None);
    }
    let fd = ancillary.drain().find_map(|message| match message {
        RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
        _ => None,
    });
    Ok(Some((String::from_utf8_lossy(&bytes[..received.bytes]).into_owned(), fd)))
}

/// Only the keeper consumes SIGCHLD through signalfd. Undo its block between fork and exec.
pub fn unblock_sigchld() -> std::io::Result<()> {
    // Safety: the mask is initialized before use. All three calls are async-signal-safe.
    unsafe {
        let mut mask = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGCHLD);
        if libc::sigprocmask(libc::SIG_UNBLOCK, &mask, std::ptr::null_mut()) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};

    use super::*;

    #[test]
    fn messages_and_descriptors_arrive() {
        let (a, b) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None).unwrap();
        let message = ToCompositor::Client { id: 3, pid: 1234, sandbox: None };
        let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        send(&a, &message.encode(), Some(&fd)).unwrap();
        send(&a, "something from the future", None).unwrap();
        drop(a);
        let (text, fd) = receive(&b).unwrap().unwrap();
        assert_eq!(ToCompositor::decode(&text), Some(message));
        assert!(fd.is_some());
        let (text, fd) = receive(&b).unwrap().unwrap();
        assert_eq!((ToCompositor::decode(&text), fd.is_none()), (None, true));
        assert!(receive(&b).unwrap().is_none());
    }

    #[test]
    fn sandboxed_clients_say_so() {
        let sandbox = Sandbox { engine: Some("org.flatpak".into()), app_id: Some("org.gimp.GIMP".into()), instance_id: None };
        let message = ToCompositor::Client { id: 3, pid: 9, sandbox: Some(sandbox) };
        assert_eq!(message.encode(), "client 3 9 sandbox org.flatpak\u{1f}org.gimp.GIMP\u{1f}");
        assert_eq!(ToCompositor::decode(&message.encode()), Some(message));
        // What an older ri3 reads of it: a client.
        let older = |text: &str| text.split(' ').take(3).collect::<Vec<_>>().join(" ");
        assert_eq!(older(&ToCompositor::Client { id: 3, pid: 9, sandbox: Some(Sandbox::default()) }.encode()), "client 3 9");
    }

    #[test]
    fn seat_messages_survive_the_way() {
        let requests = [
            ToSeat::Take,
            ToSeat::Open { path: "/dev/input/event4".into() },
            ToSeat::Close { id: 7 },
            ToSeat::SwitchTo { terminal: 3 },
            ToSeat::Settled,
        ];
        for request in requests {
            assert_eq!(ToSeat::decode(&request.encode()), Some(request));
        }
        let answers = [
            FromSeat::Taken { active: true, name: "seat0".into() },
            FromSeat::Opened { id: 7 },
            FromSeat::Failed { error: 16 },
            FromSeat::Paused,
            FromSeat::Resumed,
        ];
        for answer in answers {
            assert_eq!(FromSeat::decode(&answer.encode()), Some(answer));
        }
        assert_eq!(ToSeat::decode("something else"), None);
        assert_eq!(FromSeat::decode("opened"), None);
    }
}
