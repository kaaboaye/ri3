//! The connections of IPC clients. Whatever a client does (stops, reads slowly, asks for more than it takes), ri3 never
//! waits for it: what its socket does not take at once waits in a queue of its own, in order. Like in i3, a client that
//! takes nothing for `ipc_kill_timeout` (10 seconds) is disconnected.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ri3_ipc::{Decoder, EventType, MessageType, encode};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};

use crate::state::Ri3;

/// A client that has this much to read first gets no more replies: its requests wait in its socket.
const ENOUGH: usize = 1 << 20;
/// A client that does not keep up with its events is disconnected once this much waits for it.
const TOO_MUCH: usize = 16 << 20;
/// The longest request. (Texts for agents to type are the longest there are.)
const LONGEST_REQUEST: usize = 16 << 20;
/// Requests are handled for about this long before everything else, like the keyboard, gets its turn.
const TURN: Duration = Duration::from_millis(5);
/// More connections than this belong to a program that forgets to close them.
const MOST_CLIENTS: usize = 256;

/// Connected IPC clients and the events each subscribed to.
#[derive(Default)]
pub struct IpcClients {
    next_id: u64,
    /// The oldest first.
    clients: BTreeMap<u64, IpcClient>,
    /// When the first request of this turn of the event loop was handled.
    turn: Option<Instant>,
    /// Clients whose requests go on in the next turn.
    postponed: Vec<u64>,
    /// The program last logged for having too many connections.
    crowding: Option<i32>,
    /// Bitmask of [`EventType::bit`] subscribed to by at least one connected client.
    subscribed_mask: u32,
}

struct IpcClient {
    stream: Rc<UnixStream>,
    pid: i32,
    decoder: Decoder,
    subscriptions: u32,
    outbox: Outbox,
    /// Watches for requests.
    reader: RegistrationToken,
    /// While something waits for the client: watches for room in its socket, and the time.
    waiting: Option<[RegistrationToken; 2]>,
    /// Its requests wait for the next turn of the event loop.
    postponed: bool,
    /// Its requests wait until it has read enough.
    paused: bool,
    /// Waiting for an asynchronous reply (e.g. settled screenshot or wait_for_window); no further requests are
    /// decoded until it is sent, keeping replies in strict request order like i3.
    pending_reply: bool,
    /// It sends no more requests, only what waits for it is left.
    finished: bool,
}

impl IpcClient {
    fn reader_disabled(&self) -> bool {
        self.paused || self.finished || self.pending_reply
    }
}

/// Messages a client has not taken yet.
struct Outbox {
    messages: VecDeque<Rc<[u8]>>,
    /// How much of the first one it has.
    sent: usize,
    bytes: usize,
    /// When it last took something, or had nothing to take.
    progress: Instant,
}

impl Outbox {
    fn new() -> Outbox {
        Outbox { messages: VecDeque::new(), sent: 0, bytes: 0, progress: Instant::now() }
    }

    fn push(&mut self, message: Rc<[u8]>) {
        if self.messages.is_empty() {
            self.progress = Instant::now();
        }
        self.bytes += message.len();
        self.messages.push_back(message);
    }

    /// Writes as much as `to` takes without waiting.
    fn flush(&mut self, mut to: impl Write) -> io::Result<()> {
        while let Some(message) = self.messages.front() {
            match to.write(&message[self.sent..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.progress = Instant::now();
                    self.bytes -= n;
                    self.sent += n;
                    if self.sent == message.len() {
                        self.messages.pop_front();
                        self.sent = 0;
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}

impl IpcClients {
    fn turn_is_over(&self) -> bool {
        self.turn.is_some_and(|since| since.elapsed() > TURN)
    }

    pub fn is_subscribed(&self, client: u64, event: EventType) -> bool {
        self.clients.get(&client).is_some_and(|c| c.subscriptions & event.bit() != 0)
    }

    pub fn has_subscribers(&self, event: EventType) -> bool {
        self.subscribed_mask & event.bit() != 0
    }

    pub fn subscribed_mask(&self) -> u32 {
        self.subscribed_mask
    }

    /// Returns whether the client is still there.
    pub fn subscribe(&mut self, client: u64, events: impl IntoIterator<Item = EventType>) -> bool {
        let Some(client) = self.clients.get_mut(&client) else { return false };
        for event in events {
            client.subscriptions |= event.bit();
            self.subscribed_mask |= event.bit();
        }
        true
    }

    fn recompute_subscribed_mask(&mut self) {
        self.subscribed_mask = self.clients.values().fold(0, |mask, c| mask | c.subscriptions);
    }

    /// The oldest connection of the program that has the most.
    fn one_of_the_crowd(&self) -> Option<(u64, i32)> {
        let mut crowds: HashMap<i32, (usize, u64)> = HashMap::new();
        for (&id, client) in &self.clients {
            crowds.entry(client.pid).or_insert((0, id)).0 += 1;
        }
        crowds.into_iter().max_by_key(|(_, (count, _))| *count).map(|(pid, (_, oldest))| (oldest, pid))
    }
}

/// The program behind a connection, for the log.
fn program(pid: i32) -> String {
    match std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        Ok(name) => format!("{} ({pid})", name.trim()),
        Err(_) => format!("process {pid}"),
    }
}

impl Ri3 {
    pub fn add_ipc_client(&mut self, stream: UnixStream) -> io::Result<()> {
        stream.set_nonblocking(true)?;
        let pid = rustix::net::sockopt::socket_peercred(&stream).map_or(0, |peer| peer.pid.as_raw_nonzero().get());
        while self.ipc_clients.clients.len() >= MOST_CLIENTS
            && let Some((oldest, pid)) = self.ipc_clients.one_of_the_crowd()
        {
            if self.ipc_clients.crowding.replace(pid) != Some(pid) {
                tracing::warn!(program = program(pid), "too many IPC connections, closing its oldest ones");
            }
            self.remove_ipc_client(oldest);
        }

        let id = self.ipc_clients.next_id;
        self.ipc_clients.next_id += 1;
        let stream = Rc::new(stream);
        let source = Generic::new(stream.clone(), Interest::READ, Mode::Level);
        let reader = self
            .loop_handle
            .insert_source(source, move |_, _, state| {
                let _step = crate::stall::step("IPC requests");
                Ok(state.ipc_client_sent(id))
            })
            .map_err(|err| io::Error::other(err.to_string()))?;
        let client = IpcClient {
            stream,
            pid,
            decoder: Decoder::with_limit(LONGEST_REQUEST),
            subscriptions: 0,
            outbox: Outbox::new(),
            reader,
            waiting: None,
            postponed: false,
            paused: false,
            pending_reply: false,
            finished: false,
        };
        self.ipc_clients.clients.insert(id, client);
        Ok(())
    }

    fn remove_ipc_client(&mut self, id: u64) {
        self.cancel_agent_waits(id);
        let Some(client) = self.ipc_clients.clients.remove(&id) else { return };
        if client.subscriptions != 0 {
            self.ipc_clients.recompute_subscribed_mask();
            self.tree.set_event_mask(self.ipc_clients.subscribed_mask());
        }
        // Tells the client, and wakes the event loop. Its sources go once all events of this turn are handled, as there may
        // be more for them.
        let _ = client.stream.shutdown(Shutdown::Both);
        self.loop_handle.insert_idle(move |state| {
            if client.reader_disabled() {
                // Only what is watched for can be taken out without a complaint in the log.
                let _ = state.loop_handle.enable(&client.reader);
            }
            for source in client.waiting.into_iter().flatten().chain([client.reader]) {
                state.loop_handle.remove(source);
            }
        });
    }

    fn disconnect_ipc_client(&mut self, id: u64, reason: &str) {
        if let Some(client) = self.ipc_clients.clients.get(&id) {
            let (program, unread) = (program(client.pid), client.outbox.bytes);
            tracing::warn!(program, unread, "IPC client disconnected: {reason}");
            self.remove_ipc_client(id);
        }
    }

    /// Reads what a client sent.
    fn ipc_client_sent(&mut self, id: u64) -> PostAction {
        let over = self.ipc_clients.turn_is_over();
        let Some(client) = self.ipc_clients.clients.get_mut(&id) else { return PostAction::Remove };
        // Its socket is ready in the next turn, too. What it sent before comes first.
        if over || client.postponed {
            return PostAction::Continue;
        }
        let mut buffer = [0; 16 * 1024];
        match (&*client.stream).read(&mut buffer) {
            // It may still be reading, or waiting on an asynchronous reply.
            Ok(0) if client.waiting.is_some() || client.pending_reply => {
                client.finished = true;
                return PostAction::Disable;
            }
            Ok(n) if n > 0 => client.decoder.push(&buffer[..n]),
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => return PostAction::Continue,
            Ok(_) | Err(_) => {
                self.remove_ipc_client(id);
                return PostAction::Remove;
            }
        }
        self.serve_ipc_client(id);
        match self.ipc_clients.clients.get(&id) {
            Some(client) if client.reader_disabled() => PostAction::Disable,
            Some(_) => PostAction::Continue,
            None => PostAction::Remove,
        }
    }

    /// Handles the requests of a client that have arrived completely.
    fn serve_ipc_client(&mut self, id: u64) {
        loop {
            let over = self.ipc_clients.turn_is_over();
            let Some(client) = self.ipc_clients.clients.get_mut(&id) else { return };
            if client.pending_reply {
                return;
            }
            client.paused = client.outbox.bytes > ENOUGH;
            if client.paused {
                return;
            }
            client.postponed = over;
            if over {
                return self.ipc_clients.postponed.push(id);
            }
            let (message_type, payload) = match client.decoder.next_message() {
                Ok(Some(message)) => message,
                Ok(None) => return,
                Err(err) => return self.disconnect_ipc_client(id, &err.to_string()),
            };
            self.ipc_clients.turn.get_or_insert_with(Instant::now);
            match self.handle_ipc(id, message_type, &payload) {
                Some(reply) => self.send_to_ipc_client(id, encode(message_type, &reply).into()),
                None => {
                    if let Some(client) = self.ipc_clients.clients.get_mut(&id) {
                        client.pending_reply = true;
                    }
                    return;
                }
            }
            // i3 sends the first tick event right after a successful tick subscription.
            if message_type == MessageType::Subscribe as u32 && self.ipc_clients.is_subscribed(id, EventType::Tick) {
                let tick = encode(EventType::Tick as u32, br#"{"first":true,"payload":""}"#);
                self.send_to_ipc_client(id, tick.into());
            }
        }
    }

    /// A new turn of the event loop begins: the clients that had to wait go on.
    pub fn next_ipc_turn(&mut self) {
        self.ipc_clients.turn = None;
        for id in std::mem::take(&mut self.ipc_clients.postponed) {
            // A source of its own, because the loop would sleep now.
            let go_on = self.loop_handle.insert_source(Timer::immediate(), move |_, _, state| {
                let _step = crate::stall::step("IPC requests");
                state.serve_ipc_client(id);
                state.pause_ipc_client(id);
                state.maybe_remove_finished_ipc_client(id);
                TimeoutAction::Drop
            });
            if go_on.is_err() {
                self.disconnect_ipc_client(id, "ri3 cannot go on with its requests");
            }
        }
    }

    /// Stops watching for requests of a client that has to read or wait for a deferred reply first.
    fn pause_ipc_client(&self, id: u64) {
        if let Some(client) = self.ipc_clients.clients.get(&id).filter(|c| c.reader_disabled()) {
            let _ = self.loop_handle.disable(&client.reader);
        }
    }

    fn maybe_remove_finished_ipc_client(&mut self, id: u64) {
        if let Some(client) = self.ipc_clients.clients.get(&id)
            && client.finished
            && !client.pending_reply
            && !client.postponed
            && client.outbox.messages.is_empty()
        {
            self.remove_ipc_client(id);
        }
    }

    /// Completes a deferred reply, then resumes serving any pipelined requests from the same client in order.
    pub(super) fn finish_deferred_ipc_reply(&mut self, id: u64, message: Rc<[u8]>) {
        let Some(client) = self.ipc_clients.clients.get_mut(&id) else { return };
        let was_disabled = client.reader_disabled();
        client.pending_reply = false;
        let reader = client.reader;
        self.send_to_ipc_client(id, message);
        let Some(client) = self.ipc_clients.clients.get(&id) else { return };
        if !client.paused {
            self.serve_ipc_client(id);
        }
        self.maybe_remove_finished_ipc_client(id);
        if was_disabled && self.ipc_clients.clients.get(&id).is_some_and(|c| !c.reader_disabled()) {
            let _ = self.loop_handle.enable(&reader);
        }
    }

    /// Queues a message for a client and sends what can be sent now.
    pub(super) fn send_to_ipc_client(&mut self, id: u64, message: Rc<[u8]>) {
        let Some(client) = self.ipc_clients.clients.get_mut(&id) else { return };
        client.outbox.push(message);
        if client.waiting.is_some() {
            return;
        }
        match client.outbox.flush(&*client.stream) {
            Ok(()) if client.outbox.messages.is_empty() => {}
            Ok(()) => {
                if let Err(err) = self.wait_for_ipc_client(id) {
                    self.disconnect_ipc_client(id, &err.to_string());
                }
            }
            Err(_) => self.remove_ipc_client(id),
        }
    }

    /// Watches for the moment a client takes more, for as long as that may be.
    fn wait_for_ipc_client(&mut self, id: u64) -> io::Result<()> {
        let Some(client) = self.ipc_clients.clients.get_mut(&id) else { return Ok(()) };
        let failed = |err: &dyn std::fmt::Display| io::Error::other(err.to_string());
        // A second descriptor, as one can only be watched for one thing.
        let source = Generic::new(client.stream.try_clone()?, Interest::WRITE, Mode::Level);
        let room = self.loop_handle.insert_source(source, move |_, _, state| {
            state.ipc_client_takes_more(id);
            Ok(PostAction::Continue)
        });
        let room = room.map_err(|err| failed(&err))?;
        let timer = Timer::from_duration(self.config.config.ipc_kill_timeout);
        let late = self.loop_handle.insert_source(timer, move |_, _, state| state.check_ipc_client(id));
        let late = late.map_err(|err| {
            self.loop_handle.remove(room);
            failed(&err)
        })?;
        client.waiting = Some([room, late]);
        Ok(())
    }

    fn ipc_client_takes_more(&mut self, id: u64) {
        let Some(client) = self.ipc_clients.clients.get_mut(&id) else { return };
        if client.outbox.flush(&*client.stream).is_err() {
            return self.remove_ipc_client(id);
        }
        if client.outbox.messages.is_empty() {
            for source in client.waiting.take().into_iter().flatten() {
                self.loop_handle.remove(source);
            }
            if client.finished && !client.pending_reply {
                return self.remove_ipc_client(id);
            }
        }
        if client.paused && !client.pending_reply && client.outbox.bytes < ENOUGH / 2 {
            let reader = client.reader;
            self.serve_ipc_client(id);
            if self.ipc_clients.clients.get(&id).is_some_and(|c| !c.reader_disabled()) {
                let _ = self.loop_handle.enable(&reader);
            }
        }
    }

    /// Disconnects a client that takes nothing.
    fn check_ipc_client(&mut self, id: u64) -> TimeoutAction {
        let patience = self.config.config.ipc_kill_timeout;
        let Some(client) = self.ipc_clients.clients.get(&id) else { return TimeoutAction::Drop };
        let idle = client.outbox.progress.elapsed();
        if idle < patience {
            return TimeoutAction::ToDuration(patience - idle);
        }
        self.disconnect_ipc_client(id, &format!("it took nothing for {:.1} seconds", idle.as_secs_f64()));
        TimeoutAction::Drop
    }

    /// Sends an already serialized event to every client subscribed to it.
    pub fn broadcast_json(&mut self, event: EventType, bytes: &[u8]) {
        if !self.ipc_clients.has_subscribers(event) {
            return;
        }
        let bit = event.bit();
        let ids: Vec<(u64, bool)> = self
            .ipc_clients
            .clients
            .iter()
            .filter(|(_, client)| client.subscriptions & bit != 0)
            .map(|(&id, client)| (id, client.outbox.bytes > TOO_MUCH))
            .collect();
        if ids.is_empty() {
            return;
        }
        let message: Rc<[u8]> = encode(event as u32, bytes).into();
        for (id, too_much) in ids {
            if too_much {
                self.disconnect_ipc_client(id, "it does not read its events fast enough");
            } else {
                self.send_to_ipc_client(id, message.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes a few bytes at a time, then nothing until asked again.
    struct Slow {
        room: usize,
        got: Vec<u8>,
    }

    impl Write for &mut Slow {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let n = bytes.len().min(self.room).min(3);
            if n == 0 {
                return Err(ErrorKind::WouldBlock.into());
            }
            self.room -= n;
            self.got.extend(&bytes[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn messages_arrive_whole_and_in_order() {
        let mut outbox = Outbox::new();
        let mut slow = Slow { room: 0, got: Vec::new() };
        let messages: [&[u8]; 4] = [b"first", b"2", b"the third one", b"4th"];
        for (i, message) in messages.iter().enumerate() {
            outbox.push((*message).into());
            slow.room = i;
            outbox.flush(&mut slow).unwrap();
        }
        assert_eq!(outbox.bytes, messages.concat().len() - slow.got.len());
        while !outbox.messages.is_empty() {
            slow.room = 5;
            outbox.flush(&mut slow).unwrap();
        }
        assert_eq!(slow.got, messages.concat());
        assert_eq!((outbox.bytes, outbox.sent), (0, 0));
    }

    #[test]
    fn taking_nothing_is_no_progress() {
        let mut outbox = Outbox::new();
        outbox.push(b"message".as_slice().into());
        let before = outbox.progress;
        outbox.flush(&mut Slow { room: 0, got: Vec::new() }).unwrap();
        assert_eq!(outbox.progress, before);
        outbox.push(b"another".as_slice().into());
        assert_eq!(outbox.progress, before, "a new message does not make it younger");
        outbox.flush(&mut Slow { room: 2, got: Vec::new() }).unwrap();
        assert!(outbox.progress > before);
    }
}
