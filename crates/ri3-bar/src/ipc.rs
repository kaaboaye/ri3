//! The bar's two IPC connections, like i3bar's: one for requests, one subscribed to events.

use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::path::Path;

use ri3_ipc::{Decoder, EventType, MessageType, read_message, write_message};

/// The request connection.
pub struct Ipc {
    stream: UnixStream,
}

impl Ipc {
    pub fn connect(path: &Path) -> io::Result<Ipc> {
        Ok(Ipc { stream: UnixStream::connect(path)? })
    }

    pub fn request(&mut self, message_type: MessageType, payload: &[u8]) -> io::Result<Vec<u8>> {
        write_message(&mut self.stream, message_type as u32, payload)?;
        loop {
            let (reply_type, reply) = read_message(&mut self.stream)?;
            if reply_type & ri3_ipc::EVENT_MASK == 0 {
                return Ok(reply);
            }
        }
    }

    pub fn request_json<T: serde::de::DeserializeOwned>(&mut self, t: MessageType, payload: &[u8]) -> io::Result<T> {
        let reply = self.request(t, payload)?;
        serde_json::from_slice(&reply).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Runs an i3 command, like a click on a workspace button does.
    pub fn command(&mut self, command: &str) {
        if let Err(err) = self.request(MessageType::RunCommand, command.as_bytes()) {
            eprintln!("ri3-bar: could not run {command:?}: {err}");
        }
    }
}

/// The event connection: subscribed, then read without blocking from the event loop.
pub struct Events {
    pub stream: UnixStream,
    decoder: Decoder,
}

impl Events {
    /// Connects and subscribes to what i3bar listens to, plus sway's `bar_state_update` where supported.
    pub fn connect(path: &Path) -> io::Result<Events> {
        let mut stream = UnixStream::connect(path)?;
        let mut subscribe = |events: &[EventType]| -> io::Result<bool> {
            let names: Vec<&str> = events.iter().map(|e| e.name()).collect();
            write_message(&mut stream, MessageType::Subscribe as u32, &serde_json::to_vec(&names)?)?;
            let (_, reply) = read_message(&mut stream)?;
            let reply: ri3_ipc::reply::Success = serde_json::from_slice(&reply).unwrap_or_default();
            Ok(reply.success)
        };
        if !subscribe(&[EventType::Workspace, EventType::Output, EventType::Mode, EventType::BarconfigUpdate])? {
            return Err(io::Error::other("could not subscribe to i3 events"));
        }
        // Optional: plain i3 does not know it.
        subscribe(&[EventType::BarStateUpdate])?;
        subscribe(&[EventType::Ri3Desktop])?;
        stream.set_nonblocking(true)?;
        Ok(Events { stream, decoder: Decoder::default() })
    }

    /// Reads what arrived. Returns the complete events, or `None` once the connection is gone.
    pub fn read(&mut self) -> Option<Vec<(u32, Vec<u8>)>> {
        let mut buf = [0u8; 8192];
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => return None,
                Ok(n) => self.decoder.push(&buf[..n]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        let mut events = Vec::new();
        while let Ok(Some(message)) = self.decoder.next_message() {
            events.push(message);
        }
        Some(events)
    }
}
