//! A blocking IPC client, used by `ri3-msg`, `ri3-agent` and tests.

use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{read_message, write_message, MessageType, RI3_SOCKET_ENV, SOCKET_ENV};

pub struct Client {
    stream: UnixStream,
}

/// The socket path from `RI3SOCK`, then `I3SOCK`.
pub fn socket_path_from_env() -> Option<PathBuf> {
    std::env::var_os(RI3_SOCKET_ENV).or_else(|| std::env::var_os(SOCKET_ENV)).map(PathBuf::from)
}

impl Client {
    pub fn connect(path: impl AsRef<Path>) -> io::Result<Client> {
        Ok(Client { stream: UnixStream::connect(path)? })
    }

    pub fn connect_env() -> io::Result<Client> {
        let path = socket_path_from_env().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("neither {RI3_SOCKET_ENV} nor {SOCKET_ENV} is set"))
        })?;
        Client::connect(path)
    }

    /// How long a request may take.
    pub fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(timeout))?;
        self.stream.set_write_timeout(Some(timeout))
    }

    /// Writes a request without waiting for its reply.
    pub fn send(&mut self, message_type: u32, payload: &[u8]) -> io::Result<()> {
        write_message(&mut self.stream, message_type, payload)
    }

    /// Waits for the next reply, skipping any events in between.
    pub fn recv(&mut self) -> io::Result<Vec<u8>> {
        loop {
            let (reply_type, reply) = read_message(&mut self.stream)?;
            if reply_type & crate::EVENT_MASK == 0 {
                return Ok(reply);
            }
        }
    }

    /// Sends a request and waits for its reply, skipping any events in between.
    pub fn request(&mut self, message_type: u32, payload: &[u8]) -> io::Result<Vec<u8>> {
        self.send(message_type, payload)?;
        self.recv()
    }

    pub fn request_json<T: serde::de::DeserializeOwned>(&mut self, t: MessageType, payload: &[u8]) -> io::Result<T> {
        let reply = self.request(t as u32, payload)?;
        serde_json::from_slice(&reply).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Blocks for the next event (after a `SUBSCRIBE`).
    pub fn next_event(&mut self) -> io::Result<(u32, Vec<u8>)> {
        read_message(&mut self.stream)
    }
}
