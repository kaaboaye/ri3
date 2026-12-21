//! The Wayland wire format: messages as arguments, and back. A message is the id of the object it is for, its
//! size and opcode, then the arguments in 32-bit units; file descriptors travel next to the bytes.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::rc::Rc;

use wayland_client::backend::protocol::{ArgumentType, MessageDesc};

/// Size of a message's header.
pub const HEADER: usize = 8;

#[derive(Debug, Clone)]
pub enum Arg {
    /// Int, uint or fixed.
    Number(u32),
    /// `None` is a null string.
    Str(Option<Vec<u8>>),
    Array(Vec<u8>),
    /// An object's id, 0 for null.
    Object(u32),
    NewId(u32),
    Fd(Rc<OwnedFd>),
}

impl Arg {
    pub fn number(&self) -> Option<u32> {
        match self {
            Arg::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn string(&self) -> Option<&str> {
        match self {
            Arg::Str(Some(s)) => std::str::from_utf8(s).ok(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub object: u32,
    pub opcode: u16,
    /// Of the whole message, header included.
    pub size: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Malformed {
    Size,
    Argument,
    MissingFd,
}

/// The word (an id or number) at `at` in a message's arguments, if they are that long.
pub fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The header of the next message, or `None` if `bytes` does not hold all of the message yet.
pub fn header(bytes: &[u8]) -> Result<Option<Header>, Malformed> {
    let (Some(object), Some(second)) = (word(bytes, 0), word(bytes, 4)) else { return Ok(None) };
    let size = (second >> 16) as usize;
    if size < HEADER || !size.is_multiple_of(4) {
        return Err(Malformed::Size);
    }
    Ok((bytes.len() >= size).then_some(Header { object, opcode: second as u16, size }))
}

/// Takes `len` bytes, and their padding to whole words, off the front of `rest`.
fn take<'a>(rest: &mut &'a [u8], len: usize) -> Result<&'a [u8], Malformed> {
    let (padded, tail) = rest.split_at_checked(len.next_multiple_of(4)).ok_or(Malformed::Argument)?;
    *rest = tail;
    Ok(&padded[..len])
}

fn take_word(rest: &mut &[u8]) -> Result<u32, Malformed> {
    Ok(word(take(rest, 4)?, 0).unwrap_or_default())
}

/// Reads the arguments of a message (`bytes` without its header), taking its file descriptors from `fds`.
pub fn parse(desc: &MessageDesc, bytes: &[u8], fds: &mut VecDeque<OwnedFd>) -> Result<Vec<Arg>, Malformed> {
    let mut rest = bytes;
    let argument = |argument: &ArgumentType| {
        Ok(match argument {
            ArgumentType::Int | ArgumentType::Uint | ArgumentType::Fixed => Arg::Number(take_word(&mut rest)?),
            ArgumentType::Object(_) => Arg::Object(take_word(&mut rest)?),
            ArgumentType::NewId => Arg::NewId(take_word(&mut rest)?),
            ArgumentType::Fd => Arg::Fd(Rc::new(fds.pop_front().ok_or(Malformed::MissingFd)?)),
            ArgumentType::Array => {
                let len = take_word(&mut rest)?;
                Arg::Array(take(&mut rest, len as usize)?.to_vec())
            }
            ArgumentType::Str(_) => {
                // The length counts the final NUL; 0 is a null string.
                let len = take_word(&mut rest)?;
                Arg::Str(take(&mut rest, len as usize)?.split_last().map(|(_, s)| s.to_vec()))
            }
        })
    };
    desc.signature.iter().map(argument).collect()
}

/// The arguments of a message with only numbers (int, uint, fixed) in `bytes`, as [`parse`] takes them.
pub fn numbers<'a>(desc: &MessageDesc, bytes: &'a [u8]) -> Result<&'a [u8], Malformed> {
    bytes.get(..4 * desc.signature.len()).ok_or(Malformed::Argument)
}

/// Appends a message to `out` and its file descriptors to `fds`.
pub fn write(object: u32, opcode: u16, args: &[Arg], out: &mut Vec<u8>, fds: &mut VecDeque<Rc<OwnedFd>>) {
    let start = out.len();
    out.extend(object.to_ne_bytes());
    out.extend([0; 4]);
    let padded = |out: &mut Vec<u8>, contents: &[u8]| {
        out.extend(contents);
        out.resize(out.len().next_multiple_of(4), 0);
    };
    for arg in args {
        match arg {
            Arg::Number(n) | Arg::Object(n) | Arg::NewId(n) => out.extend(n.to_ne_bytes()),
            Arg::Str(None) => out.extend([0; 4]),
            Arg::Str(Some(s)) => {
                out.extend((s.len() as u32 + 1).to_ne_bytes());
                padded(out, &[s, &[0][..]].concat());
            }
            Arg::Array(a) => {
                out.extend((a.len() as u32).to_ne_bytes());
                padded(out, a);
            }
            Arg::Fd(fd) => fds.push_back(fd.clone()),
        }
    }
    let size = ((out.len() - start) as u32) << 16 | u32::from(opcode);
    out[start + 4..start + 8].copy_from_slice(&size.to_ne_bytes());
}

#[cfg(test)]
mod tests {
    use wayland_client::Proxy;
    use wayland_client::protocol::{wl_registry, wl_shm};

    use super::*;

    #[test]
    fn messages_survive_a_round_trip() {
        let bind = &wl_registry::WlRegistry::interface().requests[0];
        let args = [Arg::Number(7), Arg::Str(Some(b"wl_seat".to_vec())), Arg::Number(5), Arg::NewId(9)];
        let (mut out, mut fds) = (Vec::new(), VecDeque::new());
        write(2, 0, &args, &mut out, &mut fds);
        assert_eq!(header(&out).unwrap(), Some(Header { object: 2, opcode: 0, size: out.len() }));
        let parsed = parse(bind, &out[HEADER..], &mut VecDeque::new()).unwrap();
        assert_eq!(parsed[1].string(), Some("wl_seat"));
        assert_eq!(parsed[2].number(), Some(5));
        assert!(matches!(parsed[3], Arg::NewId(9)));
    }

    #[test]
    fn numbers_are_taken_as_parse_takes_them() {
        let motion = &wayland_client::protocol::wl_pointer::WlPointer::interface().events[2];
        let bytes: Vec<u8> = [7u32, 256, 512, 9].iter().flat_map(|n| n.to_ne_bytes()).collect();
        assert_eq!(numbers(motion, &bytes), Ok(&bytes[..12]));
        assert_eq!(numbers(motion, &bytes[..8]), Err(Malformed::Argument));
        let parsed = parse(motion, &bytes, &mut VecDeque::new()).unwrap();
        let (mut out, mut fds) = (Vec::new(), VecDeque::new());
        write(3, 2, &parsed, &mut out, &mut fds);
        assert_eq!(&out[HEADER..], &bytes[..12]);
    }

    #[test]
    fn incomplete_messages_wait_for_more() {
        let (mut out, mut fds) = (Vec::new(), VecDeque::new());
        write(1, 0, &[Arg::NewId(2)], &mut out, &mut fds);
        assert_eq!(header(&out[..6]), Ok(None));
        assert_eq!(header(&out[..8]), Ok(None));
        assert!(header(&out).unwrap().is_some());
    }

    #[test]
    fn a_length_beyond_the_message_is_refused() {
        let bind = &wl_registry::WlRegistry::interface().requests[0];
        let bytes: Vec<u8> = [7u32, 4000, 0].iter().flat_map(|n| n.to_ne_bytes()).collect();
        assert_eq!(parse(bind, &bytes, &mut VecDeque::new()).unwrap_err(), Malformed::Argument);
        let pool = &wl_shm::WlShm::interface().requests[0];
        let bytes: Vec<u8> = [7u32, 4096].iter().flat_map(|n| n.to_ne_bytes()).collect();
        assert_eq!(parse(pool, &bytes, &mut VecDeque::new()).unwrap_err(), Malformed::MissingFd);
    }
}
