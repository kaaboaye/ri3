//! Moves one client's messages between its socket and the compositor's.

use std::collections::VecDeque;
use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::Instant;

use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
    SocketFlags, SocketType, recvmsg, sendmsg, socketpair,
};

use crate::connection::{Connection, Outbox};
use crate::wire;

/// libwayland takes no more file descriptors than this at once.
const MAX_FDS: usize = 28;
/// The most one message may carry (the kernel's limit).
const MAX_FDS_IN: usize = 253;
/// When a side does not read, the other one is not read either once this much is waiting for it.
const FULL: usize = 1 << 20;

/// Messages that came in, not yet handled.
#[derive(Default)]
struct Inbox {
    bytes: Vec<u8>,
    fds: VecDeque<OwnedFd>,
}

pub struct Client {
    pub id: u64,
    pub pid: i32,
    /// It came through a sandbox's socket.
    pub sandbox: Option<crate::control::Sandbox>,
    pub socket: OwnedFd,
    /// Our end of the connection to ri3, while there is one.
    pub server: Option<OwnedFd>,
    /// How many connections to ri3 it had, so the number of the one in `server`: a new socket can get the file
    /// descriptor number of one closed before it.
    pub links: u64,
    /// When ri3 ended the connection.
    pub abandoned: Option<Instant>,
    /// The client's windows have not come back yet: since it was connected to ri3, and from the moment ri3 answered on,
    /// which the time for their sizes counts from.
    pub restoring: Option<Instant>,
    pub connection: Connection,
    from_client: Inbox,
    from_server: Inbox,
}

/// The client is gone, or said something that makes no sense.
#[derive(Debug)]
pub struct Closed(pub Option<String>);

impl From<Errno> for Closed {
    fn from(err: Errno) -> Closed {
        Closed((err != Errno::PIPE && err != Errno::CONNRESET).then(|| err.to_string()))
    }
}

impl Client {
    pub fn new(id: u64, pid: i32, socket: OwnedFd) -> Client {
        Client {
            id,
            pid,
            sandbox: None,
            socket,
            server: None,
            links: 0,
            abandoned: None,
            restoring: None,
            connection: Connection::new(),
            from_client: Inbox::default(),
            from_server: Inbox::default(),
        }
    }

    /// Connects to a ri3 that just started. Returns its end of the connection.
    pub fn connect(&mut self, now: Instant) -> Result<OwnedFd, Closed> {
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (ours, theirs) = socketpair(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
        self.attach(ours, now)?;
        Ok(theirs)
    }

    /// Connects to a ri3 that just started, through our end of a connection.
    pub fn attach(&mut self, ours: OwnedFd, now: Instant) -> Result<(), Closed> {
        // What the client said while there was no ri3 changes what has to be put back.
        self.read_client()?;
        let had_server = self.server.replace(ours).is_some();
        self.links += 1;
        // A connection that never had a compositor has nothing to put back.
        if self.abandoned.take().is_some() || had_server {
            self.from_server = Inbox::default();
            self.connection.restart();
            self.restoring = (!self.connection.is_live()).then_some(now);
        }
        Ok(())
    }

    /// What the sockets have to be watched for: reading and writing, for the client and for ri3.
    pub fn interest(&self) -> [(bool, bool); 2] {
        let (to_client, to_server) = (&self.connection.to_client.bytes, &self.connection.to_server.bytes);
        let client_can_talk = self.server.is_some() && self.connection.is_live() && to_server.len() < FULL;
        [(client_can_talk, !to_client.is_empty()), (to_client.len() < FULL, !to_server.is_empty())]
    }

    /// Moves everything that can be moved now, after the client's socket (`client`), ri3's (`server`) or both said
    /// that there is something to read, room to write or that they hung up.
    pub fn transfer(&mut self, client: bool, server: bool) -> Result<(), Closed> {
        let [(from_client, to_client), (from_server, _)] = self.interest();
        if client && !from_client && !to_client {
            // Watched for neither, so it hung up or failed. Otherwise each wait would say so again at once, a turn of the
            // keeper for nothing, until ri3 takes the client back (during a restart: up to a second at full speed).
            return Err(Closed(None));
        }
        if from_server && server {
            self.read_server()?;
        }
        if from_client && client {
            self.read_client()?;
        }
        self.flush()
    }

    fn read_client(&mut self) -> Result<(), Closed> {
        let open = fill(self.socket.as_fd(), &mut self.from_client)?;
        self.handle_requests()?;
        if open { Ok(()) } else { Err(Closed(None)) }
    }

    /// Passes on requests for as long as the connection is live; the rest waits.
    fn handle_requests(&mut self) -> Result<(), Closed> {
        let mut at = 0;
        while self.connection.is_live()
            && let Some(header) = wire::header(&self.from_client.bytes[at..]).map_err(|_| nonsense("a bad message size"))?
        {
            let body = &self.from_client.bytes[at + wire::HEADER..at + header.size];
            self.connection.request(header, body, &mut self.from_client.fds).map_err(|err| nonsense(&err))?;
            at += header.size;
        }
        self.from_client.bytes.drain(..at);
        Ok(())
    }

    fn read_server(&mut self) -> Result<(), Closed> {
        let Some(server) = &self.server else { return Ok(()) };
        let open = fill(server.as_fd(), &mut self.from_server).unwrap_or(false);
        let sizing = self.connection.waits_for_sizes();
        let mut at = 0;
        while let Some(header) = wire::header(&self.from_server.bytes[at..]).map_err(|_| nonsense("a bad event size"))? {
            let body = &self.from_server.bytes[at + wire::HEADER..at + header.size];
            self.connection.server_event(header, body, &mut self.from_server.fds).map_err(|err| nonsense(&err))?;
            at += header.size;
        }
        self.from_server.bytes.drain(..at);
        if let Some(error) = self.connection.error.take() {
            let _ = flush(self.socket.as_fd(), &mut self.connection.to_client);
            return Err(Closed(Some(format!("protocol error: {error}"))));
        }
        if !open {
            // Either ri3 threw the client out or it is ending itself; time will tell.
            self.server = None;
            self.abandoned = Some(Instant::now());
        }
        if self.connection.is_live() {
            self.restoring = None;
            // What the client said while it was waiting.
            self.handle_requests()?;
        } else if !sizing && self.connection.waits_for_sizes() {
            // The time for sizes starts once ri3 answers: before that it may still be starting up (on real hardware it
            // takes about a second to open the input devices after it took the apps).
            self.restoring = Some(Instant::now());
        }
        Ok(())
    }

    /// ri3 ended: takes in what it said last.
    pub fn disconnect(&mut self) -> Result<(), Closed> {
        if self.server.is_some() {
            self.read_server()?;
            self.server = None;
            self.abandoned.get_or_insert_with(Instant::now);
        }
        flush(self.socket.as_fd(), &mut self.connection.to_client)?;
        Ok(())
    }

    /// Continues without the sizes ri3 has not told.
    pub fn stop_waiting(&mut self) -> Result<(), Closed> {
        self.connection.stop_waiting();
        self.restoring = None;
        self.handle_requests()?;
        self.flush()
    }

    pub fn flush(&mut self) -> Result<(), Closed> {
        if let Some(server) = &self.server
            && flush(server.as_fd(), &mut self.connection.to_server).is_err()
        {
            // Reading tells what happened to it.
            self.connection.to_server = Outbox::default();
        }
        flush(self.socket.as_fd(), &mut self.connection.to_client)?;
        Ok(())
    }
}

fn nonsense(what: &str) -> Closed {
    Closed(Some(what.to_string()))
}

/// Reads what is there. `false` at the end of the connection.
fn fill(socket: BorrowedFd<'_>, inbox: &mut Inbox) -> rustix::io::Result<bool> {
    thread_local! {
        /// Not cleared for each read: 16 KiB of zeros at every message through the keeper.
        static BUFFER: std::cell::RefCell<Box<[u8]>> = std::cell::RefCell::new(vec![0; 16 * 1024].into_boxed_slice());
    }
    BUFFER.with_borrow_mut(|buffer| fill_with(socket, inbox, buffer))
}

fn fill_with(socket: BorrowedFd<'_>, inbox: &mut Inbox, buffer: &mut [u8]) -> rustix::io::Result<bool> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS_IN))];
    while inbox.bytes.len() < FULL {
        let mut ancillary = RecvAncillaryBuffer::new(&mut space);
        let flags = RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT;
        let received = match recvmsg(socket, &mut [IoSliceMut::new(buffer)], &mut ancillary, flags) {
            Ok(received) => received.bytes,
            Err(Errno::AGAIN) => return Ok(true),
            Err(Errno::INTR) => continue,
            Err(err) => return Err(err),
        };
        for message in ancillary.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = message {
                inbox.fds.extend(fds);
            }
        }
        if received == 0 {
            return Ok(false);
        }
        inbox.bytes.extend(&buffer[..received]);
        if received < buffer.len() {
            return Ok(true);
        }
    }
    Ok(true)
}

/// Sends as much as the socket takes.
fn flush(socket: BorrowedFd<'_>, outbox: &mut Outbox) -> rustix::io::Result<()> {
    while !outbox.bytes.is_empty() {
        // Descriptors go no later than the message they belong to, and not too many at once.
        let count = outbox.fds.len().min(MAX_FDS);
        let until = outbox.fd_positions.get(count).map_or(outbox.bytes.len(), |position| (position - outbox.sent) as usize);
        let fds: Vec<BorrowedFd<'_>> = outbox.fds.iter().take(count).map(|fd| fd.as_fd()).collect();
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !fds.is_empty() {
            ancillary.push(SendAncillaryMessage::ScmRights(&fds));
        }
        let flags = SendFlags::NOSIGNAL | SendFlags::DONTWAIT;
        match sendmsg(socket, &[IoSlice::new(&outbox.bytes[..until])], &mut ancillary, flags) {
            Ok(sent) => {
                outbox.bytes.drain(..sent);
                outbox.fds.drain(..count);
                outbox.fd_positions.drain(..count);
                outbox.sent += sent as u64;
            }
            Err(Errno::AGAIN) => return Ok(()),
            Err(Errno::INTR) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    #[test]
    fn many_descriptors_are_sent_in_portions() {
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (a, b) = socketpair(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
        let mut outbox = Outbox::default();
        let null: Rc<OwnedFd> = Rc::new(std::fs::File::open("/dev/null").unwrap().into());
        for i in 0..100 {
            outbox.write(i, 0, &[wire::Arg::Number(i), wire::Arg::Fd(null.clone())]);
        }
        let expected = outbox.bytes.clone();
        let mut inbox = Inbox::default();
        while !outbox.bytes.is_empty() {
            flush(a.as_fd(), &mut outbox).unwrap();
            fill(b.as_fd(), &mut inbox).unwrap();
        }
        while inbox.bytes.len() < expected.len() {
            fill(b.as_fd(), &mut inbox).unwrap();
        }
        assert_eq!(inbox.bytes, expected);
        assert_eq!(inbox.fds.len(), 100);
        drop(a);
        assert!(!fill(b.as_fd(), &mut inbox).unwrap());
    }

    #[test]
    fn idle_client_without_registry_restores_at_once() {
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (client_end, _client_peer) = socketpair(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
        let (server_1, _peer_1) = socketpair(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
        let (server_2, _peer_2) = socketpair(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
        let mut client = Client::new(1, 0, client_end);
        client.attach(server_1, Instant::now()).unwrap();
        assert!(client.restoring.is_none());
        // After a restart, a client that never created a registry is live right away and must not hold up Restored.
        client.attach(server_2, Instant::now()).unwrap();
        assert!(client.connection.is_live());
        assert!(client.restoring.is_none());
    }

    #[test]
    fn a_client_that_hangs_up_while_there_is_no_ri3_is_let_go() {
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (client_end, client_peer) = socketpair(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
        let mut client = Client::new(1, 0, client_end);
        // Between two ri3s nothing is read from the client, so only a hang-up wakes the keeper for it.
        assert_eq!(client.interest()[0], (false, false));
        drop(client_peer);
        let mut polled = [rustix::event::PollFd::new(&client.socket, rustix::event::PollFlags::empty())];
        rustix::event::poll(&mut polled, Some(&rustix::event::Timespec::default())).unwrap();
        assert!(polled[0].revents().contains(rustix::event::PollFlags::HUP));
        assert!(matches!(client.transfer(true, false), Err(Closed(None))));
    }
}
