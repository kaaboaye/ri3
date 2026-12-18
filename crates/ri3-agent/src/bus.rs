//! D-Bus connections that turn a large message away before reading it.
//!
//! zbus takes every message in whole, up to 128 MiB, before anyone can look at its size, and the buses of a session
//! pass on up to 1 GB (the accessibility bus has the configuration at-spi2-core comes with). An app in the session could
//! so make `ri3-agent` take in that much for one reply. Here zbus talks to one end of a socket pair, and a thread copies
//! what the bus sends to the other end, a message at a time: as soon as a message's first 16 bytes say it is larger than
//! [`MAX_MESSAGE`], the connection ends, and with it whatever was asked.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use zbus::address::transport::{Transport, UnixSocket};

/// The largest message `ri3-agent` takes. Its own requests get small replies; anything AT-SPI says that it reads is
/// taken apart only up to 64 KiB anyway.
pub const MAX_MESSAGE: usize = 1 << 20;

/// Connects to the bus at `address` (`unix:path=…` or `unix:abstract=…`).
pub async fn connect(address: &str, timeout: Duration) -> zbus::Result<zbus::Connection> {
    let parsed: zbus::Address = address.parse()?;
    let bus = match parsed.transport() {
        Transport::Unix(unix) => match unix.path() {
            UnixSocket::File(path) => UnixStream::connect(path)?,
            UnixSocket::Abstract(name) => {
                use std::os::linux::net::SocketAddrExt;
                use std::os::unix::ffi::OsStrExt;
                UnixStream::connect_addr(&std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())?)?
            }
            _ => return Err(zbus::Error::Address("not a socket to connect to".into())),
        },
        _ => return Err(zbus::Error::Address("only unix sockets".into())),
    };
    zbus::connection::Builder::unix_stream(bounded(bus, MAX_MESSAGE)?).method_timeout(timeout).build().await
}

/// A socket that gets what `bus` sends, up to the first message larger than `limit`, and sends `bus` what it is given.
fn bounded(bus: UnixStream, limit: usize) -> io::Result<UnixStream> {
    let (ours, theirs) = UnixStream::pair()?;
    let (bus_in, ours_out) = (bus.try_clone()?, ours.try_clone()?);
    // Either way ends both: a connection that zbus closes, or one the bus or the limit ends.
    let end = |a: &UnixStream, b: &UnixStream| {
        let _ = a.shutdown(Shutdown::Both);
        let _ = b.shutdown(Shutdown::Both);
    };
    std::thread::spawn(move || {
        let (mut from, mut to) = (&ours, &bus);
        let mut buffer = [0u8; 16 * 1024];
        while let Ok(n) = from.read(&mut buffer) {
            if n == 0 || to.write_all(&buffer[..n]).is_err() {
                break;
            }
        }
        end(&ours, &bus);
    });
    std::thread::spawn(move || {
        let (mut from, mut to) = (&bus_in, &ours_out);
        let mut framing = Framing::new(limit);
        let mut buffer = [0u8; 16 * 1024];
        loop {
            // Never past the end of a message's first 16 bytes, so that one too large is refused before any of it
            // goes on.
            let want = framing.next_read().min(buffer.len());
            let n = match from.read(&mut buffer[..want]) {
                Ok(n) if n > 0 => n,
                _ => break,
            };
            if framing.feed(&buffer[..n]).is_err() || to.write_all(&buffer[..n]).is_err() {
                break;
            }
        }
        end(&bus_in, &ours_out);
    });
    Ok(theirs)
}

/// Follows what comes in: the lines of the authentication handshake (up to the server's `OK`, and its answer to
/// `NEGOTIATE_UNIX_FD` after that), then messages, each announcing its length in its first 16 bytes.
#[derive(Debug)]
struct Framing {
    limit: usize,
    /// In a line of the handshake, and the line so far.
    handshake: bool,
    line: Vec<u8>,
    /// A message came already: lines of the handshake no longer do.
    messages: bool,
    /// The first bytes of the message that comes in, and how many there are.
    header: [u8; 16],
    have: usize,
    /// Bytes of the message after its first 16 still to come.
    rest: usize,
}

impl Framing {
    fn new(limit: usize) -> Framing {
        Framing { limit, handshake: true, line: Vec::new(), messages: false, header: [0; 16], have: 0, rest: 0 }
    }

    /// How much to read next at most: the rest of a message's first 16 bytes, then of the message.
    fn next_read(&self) -> usize {
        match (self.handshake, self.rest) {
            (true, _) => 1,
            (false, 0) => 16 - self.have,
            (false, rest) => rest,
        }
    }

    /// Takes in bytes as they came. Fails for a message larger than the limit, as soon as it announces that.
    fn feed(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidData, message.to_string());
        while let Some(&first) = bytes.first() {
            // A line after `OK` (`AGREE_UNIX_FD`, `ERROR`) before the first message; messages start with `l` or `B`.
            if !self.handshake && !self.messages && self.have == 0 && first != b'l' && first != b'B' {
                self.handshake = true;
            }
            if self.handshake {
                let end = bytes.iter().position(|&b| b == b'\n');
                let take = end.map_or(bytes.len(), |e| e + 1);
                self.line.extend_from_slice(&bytes[..take]);
                bytes = &bytes[take..];
                if self.line.len() > 4096 {
                    return Err(invalid("an overlong line in the D-Bus handshake"));
                }
                if end.is_some() {
                    let done = [&b"OK"[..], b"AGREE_UNIX_FD", b"ERROR"].iter().any(|word| self.line.starts_with(word));
                    self.handshake = !done;
                    self.line.clear();
                }
            } else if self.rest > 0 {
                let take = self.rest.min(bytes.len());
                self.rest -= take;
                bytes = &bytes[take..];
            } else {
                let take = (16 - self.have).min(bytes.len());
                self.header[self.have..self.have + take].copy_from_slice(&bytes[..take]);
                self.have += take;
                bytes = &bytes[take..];
                if self.have == 16 {
                    let length = message_length(&self.header).ok_or_else(|| invalid("not a D-Bus message"))?;
                    if length > self.limit {
                        return Err(invalid("a D-Bus message larger than ri3-agent takes"));
                    }
                    self.messages = true;
                    self.rest = length - 16;
                    self.have = 0;
                }
            }
        }
        Ok(())
    }
}

/// The length of a whole message from its first 16 bytes: the fixed header, the header fields (padded to 8), the body.
fn message_length(header: &[u8; 16]) -> Option<usize> {
    let number = |at: usize| {
        let bytes = [header[at], header[at + 1], header[at + 2], header[at + 3]];
        match header[0] {
            b'l' => Some(u32::from_le_bytes(bytes) as usize),
            b'B' => Some(u32::from_be_bytes(bytes) as usize),
            _ => None,
        }
    };
    let (body, fields) = (number(4)?, number(12)?);
    (16 + fields).next_multiple_of(8).checked_add(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn header(length_body: u32, length_fields: u32) -> Vec<u8> {
        let mut h = vec![b'l', 2, 0, 1];
        h.extend_from_slice(&length_body.to_le_bytes());
        h.extend_from_slice(&1u32.to_le_bytes());
        h.extend_from_slice(&length_fields.to_le_bytes());
        h
    }

    #[test]
    fn messages_are_measured_by_their_header_whatever_the_chunks() {
        let mut framing = Framing::new(1000);
        let mut stream = b"DATA\r\nOK 0123456789abcdef0123456789abcdef\r\nAGREE_UNIX_FD\r\n".to_vec();
        // A message of 16 + 8 (fields, padded) + 100 bytes, then one too large.
        stream.extend(header(100, 5));
        stream.extend(vec![0; 8 + 100]);
        let small = stream.len();
        stream.extend(header(10_000, 0));
        for size in [1, 3, 16, 1000] {
            let mut framing = Framing::new(1000);
            let fed: io::Result<()> = stream[..small].chunks(size).try_for_each(|c| framing.feed(c));
            assert!(fed.is_ok(), "{size}");
            assert_eq!((framing.have, framing.rest), (0, 0));
            let large: io::Result<()> = stream[small..].chunks(size).try_for_each(|c| framing.feed(c));
            assert_eq!(large.unwrap_err().kind(), io::ErrorKind::InvalidData, "{size}");
        }
        // Once a message came, anything else at the start of one is no message.
        assert!(framing.feed(b"OK x\r\n").is_ok());
        assert!(framing.feed(&header(0, 0)).is_ok());
        assert!(framing.feed(&[b'x'; 16]).is_err(), "not a message");
    }

    /// A peer that authenticates the client and answers its `Hello` with a header announcing `body` bytes, then sends
    /// them. Returns how many bytes it got out before the client stopped reading.
    fn peer(stream: UnixStream, body: u32) -> std::thread::JoinHandle<usize> {
        std::thread::spawn(move || {
            let mut stream = stream;
            let mut seen = Vec::new();
            let mut buffer = [0u8; 4096];
            while !seen.windows(7).any(|w| w == b"BEGIN\r\n") {
                let n = stream.read(&mut buffer).unwrap_or(0);
                if n == 0 {
                    return 0;
                }
                seen.extend_from_slice(&buffer[..n]);
            }
            let mut sent = 0;
            let mut out = b"OK 0123456789abcdef0123456789abcdef\r\n".to_vec();
            out.extend(header(body, 0));
            out.extend(vec![0; 1 << 16]);
            loop {
                match stream.write(&out) {
                    Ok(n) if n > 0 => sent += n,
                    _ => return sent,
                }
                out = vec![0; 1 << 16];
                if sent > body as usize + 64 {
                    return sent;
                }
            }
        })
    }

    #[test]
    fn a_large_message_is_refused_before_it_is_read() {
        let (client, server) = UnixStream::pair().unwrap();
        let peer = peer(server, 100 << 20);
        let started = Instant::now();
        let built = zbus::block_on(
            zbus::connection::Builder::unix_stream(bounded(client, MAX_MESSAGE).unwrap())
                .method_timeout(Duration::from_secs(5))
                .build(),
        );
        assert!(built.is_err());
        drop(built);
        let sent = peer.join().unwrap();
        // Only what fits into the socket's buffers went out, not the 100 MiB.
        assert!(sent < 8 << 20, "{sent} bytes went out");
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
