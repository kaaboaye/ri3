//! The i3 IPC protocol, as documented in i3's `docs/ipc` and implemented in `i3/include/i3/ipc.h`.
//!
//! A message is the magic `i3-ipc`, the payload length and the message type (both `u32`, native byte
//! order), then the payload, which is JSON except for `RUN_COMMAND` and `SEND_TICK` requests.
//! ri3 adds its own message types from [`MessageType::Ri3Agent`] on; i3 clients never send those.

pub mod client;
pub mod reply;

use std::io::{self, Read, Write};
use std::path::PathBuf;

pub const MAGIC: &[u8; 6] = b"i3-ipc";
pub const HEADER_LEN: usize = MAGIC.len() + 8;
/// Bit set in the type of every event message.
pub const EVENT_MASK: u32 = 1 << 31;
/// Environment variables clients read to find the socket. i3 clients (i3-msg, i3ipc libraries) use `I3SOCK`.
pub const SOCKET_ENV: &str = "I3SOCK";
pub const RI3_SOCKET_ENV: &str = "RI3SOCK";
/// Environment variable with the [`guide_path`], for agents that look at their environment to find out where they are.
pub const GUIDE_ENV: &str = "RI3_DOCS";

/// The directory for the sockets of ri3 and its agent sessions.
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("ri3")
}

/// The guide for AI agents (docs/for-agents.md), which a running ri3 puts next to its socket.
pub fn guide_path() -> PathBuf {
    runtime_dir().join("AGENTS.md")
}

/// The end of a `--help` text, which leads to the guide if a ri3 runs here.
pub fn guide_hint() -> String {
    let path = guide_path();
    if path.is_file() { format!("\n\nHow to work in a ri3 session: {}", path.display()) } else { String::new() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum MessageType {
    RunCommand = 0,
    GetWorkspaces = 1,
    Subscribe = 2,
    GetOutputs = 3,
    GetTree = 4,
    GetMarks = 5,
    GetBarConfig = 6,
    GetVersion = 7,
    GetBindingModes = 8,
    GetConfig = 9,
    SendTick = 10,
    Sync = 11,
    GetBindingState = 12,
    /// ri3 extension: a Computer Use request for agent sessions (JSON in, JSON out).
    Ri3Agent = 0x7269_0001,
    /// ri3 extension: screen cast state and the share picker's choice (JSON in, JSON out).
    Ri3ScreenCast = 0x7269_0010,
    /// ri3 extension: the shortcuts apps have and the question about them (JSON in, JSON out).
    Ri3Shortcuts = 0x7269_0011,
    /// ri3 extension: answers for apps that want a screenshot or a color (JSON in, JSON out).
    Ri3Screenshot = 0x7269_0012,
    /// ri3 extension: RemoteDesktop portal sessions and consent prompt (JSON in, JSON out).
    Ri3RemoteDesktop = 0x7269_0013,
    /// ri3 extension: InputCapture portal sessions and consent prompt (JSON in, JSON out).
    Ri3InputCapture = 0x7269_0014,
    /// ri3 extension: how long the last changes of the layout took to get on screen (JSON out).
    Ri3Timings = 0x7269_0020,
    /// ri3 extension: frames sent to each monitor since ri3 started, and how many of them ri3 drew anew (JSON out).
    Ri3Frames = 0x7269_0021,
    /// ri3 extension: what the bar's controls show of the desktop, [`reply::DesktopState`] (JSON out).
    Ri3Desktop = 0x7269_0022,
    /// ri3 extension for tests: plugs in or unplugs a monitor of the headless backend (JSON in, JSON out).
    Ri3HeadlessOutputs = 0x7269_0030,
}

impl MessageType {
    pub fn from_u32(n: u32) -> Option<Self> {
        use MessageType::*;
        Some(match n {
            0 => RunCommand,
            1 => GetWorkspaces,
            2 => Subscribe,
            3 => GetOutputs,
            4 => GetTree,
            5 => GetMarks,
            6 => GetBarConfig,
            7 => GetVersion,
            8 => GetBindingModes,
            9 => GetConfig,
            10 => SendTick,
            11 => Sync,
            12 => GetBindingState,
            0x7269_0001 => Ri3Agent,
            0x7269_0010 => Ri3ScreenCast,
            0x7269_0011 => Ri3Shortcuts,
            0x7269_0012 => Ri3Screenshot,
            0x7269_0013 => Ri3RemoteDesktop,
            0x7269_0014 => Ri3InputCapture,
            0x7269_0020 => Ri3Timings,
            0x7269_0021 => Ri3Frames,
            0x7269_0022 => Ri3Desktop,
            0x7269_0030 => Ri3HeadlessOutputs,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum EventType {
    Workspace = EVENT_MASK,
    Output = EVENT_MASK | 1,
    Mode = EVENT_MASK | 2,
    Window = EVENT_MASK | 3,
    BarconfigUpdate = EVENT_MASK | 4,
    Binding = EVENT_MASK | 5,
    Shutdown = EVENT_MASK | 6,
    Tick = EVENT_MASK | 7,
    /// sway's `bar_state_update`: a `hide` mode bar's modifier was pressed or released.
    BarStateUpdate = EVENT_MASK | 20,
    /// ri3 extension: a new [`reply::DesktopState`].
    Ri3Desktop = EVENT_MASK | 30,
}

impl EventType {
    /// Single-bit mask identifying this event type in subscription bitmasks.
    pub const fn bit(self) -> u32 {
        1u32 << (self as u32 & !EVENT_MASK)
    }

    /// The name used in `SUBSCRIBE` payloads.
    pub fn name(self) -> &'static str {
        match self {
            EventType::Workspace => "workspace",
            EventType::Output => "output",
            EventType::Mode => "mode",
            EventType::Window => "window",
            EventType::BarconfigUpdate => "barconfig_update",
            EventType::Binding => "binding",
            EventType::Shutdown => "shutdown",
            EventType::Tick => "tick",
            EventType::BarStateUpdate => "bar_state_update",
            EventType::Ri3Desktop => "ri3_desktop",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [
            EventType::Workspace,
            EventType::Output,
            EventType::Mode,
            EventType::Window,
            EventType::BarconfigUpdate,
            EventType::Binding,
            EventType::Shutdown,
            EventType::Tick,
            EventType::BarStateUpdate,
            EventType::Ri3Desktop,
        ]
        .into_iter()
        .find(|e| e.name() == name)
    }
}

/// Encodes one message (request, reply or event).
pub fn encode(message_type: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
    out.extend_from_slice(&message_type.to_ne_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn write_message(w: &mut impl Write, message_type: u32, payload: &[u8]) -> io::Result<()> {
    w.write_all(&encode(message_type, payload))?;
    w.flush()
}

/// Reads one whole message, blocking.
pub fn read_message(r: &mut impl Read) -> io::Result<(u32, Vec<u8>)> {
    let mut header = [0u8; HEADER_LEN];
    r.read_exact(&mut header)?;
    let (len, message_type) = parse_header(&header)?;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload)?;
    Ok((message_type, payload))
}

fn parse_header(header: &[u8]) -> io::Result<(usize, u32)> {
    if &header[..MAGIC.len()] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad i3-ipc magic"));
    }
    let len = u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize;
    let message_type = u32::from_ne_bytes(header[10..14].try_into().unwrap());
    Ok((len, message_type))
}

/// Incremental decoder for non-blocking servers: feed bytes, take whole messages out.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
    limit: Option<usize>,
}

impl Decoder {
    /// One that refuses messages longer than this, for servers.
    pub fn with_limit(bytes: usize) -> Decoder {
        Decoder { buf: Vec::new(), limit: Some(bytes) }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next complete message, or `Ok(None)` if more bytes are needed.
    pub fn next_message(&mut self) -> io::Result<Option<(u32, Vec<u8>)>> {
        if self.buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let (len, message_type) = parse_header(&self.buf[..HEADER_LEN])?;
        if self.limit.is_some_and(|limit| len > limit) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a message of {len} bytes is too long")));
        }
        if self.buf.len() < HEADER_LEN + len {
            return Ok(None);
        }
        let payload = self.buf[HEADER_LEN..HEADER_LEN + len].to_vec();
        self.buf.drain(..HEADER_LEN + len);
        Ok(Some((message_type, payload)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_handles_split_and_joined_messages() {
        let mut bytes = encode(MessageType::GetTree as u32, b"");
        bytes.extend(encode(MessageType::RunCommand as u32, b"focus left"));
        let mut d = Decoder::default();
        d.push(&bytes[..5]);
        assert!(d.next_message().unwrap().is_none());
        d.push(&bytes[5..]);
        assert_eq!(d.next_message().unwrap(), Some((4, vec![])));
        assert_eq!(d.next_message().unwrap(), Some((0, b"focus left".to_vec())));
        assert_eq!(d.next_message().unwrap(), None);
    }

    #[test]
    fn rejects_bad_magic() {
        let mut d = Decoder::default();
        d.push(b"xx-ipc\0\0\0\0\0\0\0\0");
        assert!(d.next_message().is_err());
    }
}
