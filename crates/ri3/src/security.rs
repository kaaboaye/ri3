//! Where a client comes from, for the globals that reach beyond its own windows.
//!
//! Programs of an agent session belong to the session's own ri3. One that connects to the user's ri3 anyway (the socket
//! is there, under the same user) must not act as the user: it gets no virtual keyboard or pointer here. Agent
//! sessions are told by their processes: the session's first one is the parent of all the others, or adopts them.

use smithay::reexports::wayland_server::Client;

use crate::state::ClientState;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Origin {
    /// The user's own programs.
    #[default]
    User,
    /// A program of an agent session.
    AgentSession,
}

/// Where the process `pid` comes from, given the first processes of the agent sessions.
pub fn origin_of(pid: Option<u32>, sessions: &[u32]) -> Origin {
    let mut pid = pid;
    // Far more than any real chain of parents, in case /proc changes under our feet.
    for _ in 0..64 {
        let Some(current) = pid.filter(|&p| p > 1) else { break };
        if sessions.contains(&current) {
            return Origin::AgentSession;
        }
        pid = parent_of(current);
    }
    Origin::User
}

/// The process on the other end of a socket.
pub fn peer_pid(socket: &std::os::unix::net::UnixStream) -> Option<u32> {
    let credentials = rustix::net::sockopt::socket_peercred(socket).ok()?;
    Some(credentials.pid.as_raw_nonzero().get() as u32)
}

fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (name) state ppid …`; the name may hold spaces and parentheses.
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(1)?.parse().ok()
}

fn origin(client: &Client) -> Origin {
    client.get_data::<ClientState>().map(|c| c.origin.clone()).unwrap_or_default()
}

/// Whether the client may use what reaches beyond its own windows: the screen, the monitors, other windows.
pub fn is_trusted(client: &Client) -> bool {
    origin(client) == Origin::User
}

/// Whether the client may make input as if it were the user: a virtual keyboard or pointer.
pub fn may_make_input(client: &Client) -> bool {
    origin(client) == Origin::User
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_of_a_session_are_known_by_their_ancestors() {
        let me = std::process::id();
        let parent = parent_of(me).unwrap();
        assert_eq!(origin_of(Some(me), &[parent]), Origin::AgentSession);
        assert_eq!(origin_of(Some(me), &[me]), Origin::AgentSession);
        assert_eq!(origin_of(Some(me), &[]), Origin::User);
        assert_eq!(origin_of(None, &[parent]), Origin::User);
    }
}
