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
/// The Wayland socket's name; the keeper listens on it.
pub const DISPLAY_ENV: &str = "RI3_KEEPER_DISPLAY";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToCompositor {
    /// A client, connected through the socket that comes along.
    Client {
        /// Stays the same when ri3 is restarted.
        id: u64,
        pid: i32,
    },
    /// All clients from before the restart have their windows back.
    Restored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToKeeper {
    /// Clients can come.
    Ready,
    /// ri3 ends and should be started again, in its current version.
    Restart,
}

impl ToCompositor {
    pub fn encode(&self) -> String {
        match self {
            ToCompositor::Client { id, pid } => format!("client {id} {pid}"),
            ToCompositor::Restored => "restored".into(),
        }
    }

    pub fn decode(text: &str) -> Option<ToCompositor> {
        let mut words = text.split(' ');
        match words.next()? {
            "client" => Some(ToCompositor::Client { id: words.next()?.parse().ok()?, pid: words.next()?.parse().ok()? }),
            "restored" => Some(ToCompositor::Restored),
            _ => None,
        }
    }
}

impl ToKeeper {
    pub fn encode(self) -> &'static str {
        match self {
            ToKeeper::Ready => "ready",
            ToKeeper::Restart => "restart",
        }
    }

    pub fn decode(text: &str) -> Option<ToKeeper> {
        match text {
            "ready" => Some(ToKeeper::Ready),
            "restart" => Some(ToKeeper::Restart),
            _ => None,
        }
    }
}

pub fn send(socket: impl AsFd, text: &str, fd: Option<&OwnedFd>) -> rustix::io::Result<()> {
    let fds = fd.map(|fd| [fd.as_fd()]);
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if let Some(fds) = &fds {
        ancillary.push(SendAncillaryMessage::ScmRights(fds));
    }
    sendmsg(socket, &[IoSlice::new(text.as_bytes())], &mut ancillary, SendFlags::NOSIGNAL)?;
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

#[cfg(test)]
mod tests {
    use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};

    use super::*;

    #[test]
    fn messages_and_descriptors_arrive() {
        let (a, b) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None).unwrap();
        let message = ToCompositor::Client { id: 3, pid: 1234 };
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
}
