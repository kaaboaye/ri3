//! Where a client comes from, for the globals that reach beyond its own windows.
//!
//! - Apps in a sandbox (Flatpak) connect through a socket the sandbox made with `wp_security_context_v1`. They do not
//!   see what would let them watch or act as the user behind the desktop portal's back: screen capture
//!   (`wlr-screencopy`, `ext-image-copy-capture` and its sources), the clipboard without a focused window
//!   (`data-control`), the lists of windows and workspaces (`wlr-foreign-toplevel-management`,
//!   `ext-foreign-toplevel-list`, `ext-workspace`), the monitors (`output-management`, `output-power-management`,
//!   `gamma-control`), making input (`virtual-keyboard`, `virtual-pointer`, `input-method`), the lock screen
//!   (`session-lock`), surfaces above windows (`layer-shell`), and `security-context` itself. Everything for their
//!   own windows they keep, also `keyboard-shortcuts-inhibit` (Super+Escape takes the keys back) and `idle-inhibit`.
//!   `sandbox_allow APP_ID WHAT` in the config allows one of these groups for an app (a panel needs `layer_shell`).
//! - Programs of an agent session belong to the session's own ri3. One that connects to the user's ri3 anyway (the
//!   socket is there, under the same user) gets none of that either. Agent sessions are told by their processes: the
//!   session's first one is the parent of all the others, or adopts them.
//!
//! With `ri3-session`, the sandbox's socket is the keeper's, which tells ri3 what comes through it; without it, ri3's.

use std::sync::Arc;

use smithay::reexports::wayland_server::{Client, DisplayHandle};
use smithay::wayland::security_context::{
    SecurityContext, SecurityContextHandler, SecurityContextListenerSource, SecurityContextState,
};

use crate::state::{ClientState, Ri3};

/// `wp_security_context_manager_v1`, for clients that are not in a sandbox already.
pub fn create_global(dh: &DisplayHandle) -> SecurityContextState {
    SecurityContextState::new::<Ri3, _>(dh, |client| !is_sandboxed(client))
}

/// Without `ri3-session`, ri3 listens on the sandbox's socket itself.
impl SecurityContextHandler for Ri3 {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        let sandbox = ri3_keeper::control::Sandbox {
            engine: context.sandbox_engine,
            app_id: context.app_id,
            instance_id: context.instance_id,
        };
        tracing::info!(?sandbox, "an app in a sandbox has a socket of its own");
        let inserted = self.loop_handle.insert_source(source, move |stream, _, state| {
            let origin = Origin::sandboxed(sandbox.clone(), &state.config.config);
            let data = Arc::new(ClientState { origin, ..ClientState::default() });
            if let Err(err) = state.display_handle.insert_client(stream, data) {
                tracing::warn!(?err, "failed to add a sandboxed Wayland client");
            }
        });
        if let Err(err) = inserted {
            tracing::warn!(?err, "cannot listen on a sandbox's socket");
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Origin {
    /// The user's own programs.
    #[default]
    User,
    /// A program of an agent session.
    AgentSession,
    /// An app in a sandbox, and what it may use nonetheless.
    Sandboxed(Box<Sandboxed>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandboxed {
    pub engine: Option<String>,
    pub app_id: Option<String>,
    pub instance_id: Option<String>,
    pub allowed: Vec<Capability>,
}

/// Groups of globals that reach beyond a client's own windows, see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    LayerShell,
    ScreenCapture,
    Clipboard,
    Windows,
    Outputs,
    Input,
    Lock,
    SessionManagement,
}

impl Capability {
    /// By its name in `sandbox_allow`.
    fn named(name: &str) -> Option<Capability> {
        Some(match name {
            "layer_shell" => Capability::LayerShell,
            "screen_capture" => Capability::ScreenCapture,
            "clipboard" => Capability::Clipboard,
            "windows" => Capability::Windows,
            "outputs" => Capability::Outputs,
            "input" => Capability::Input,
            "lock" => Capability::Lock,
            "session_management" => Capability::SessionManagement,
            _ => return None,
        })
    }
}

impl Origin {
    /// An app in a sandbox, with what the config allows it.
    pub fn sandboxed(sandbox: ri3_keeper::control::Sandbox, config: &ri3_config::config::Config) -> Origin {
        let app = sandbox.app_id.as_deref();
        let allowed = config.sandbox_allow.iter().filter(|(a, _)| Some(a.as_str()) == app).filter_map(|(_, what)| Capability::named(what));
        Origin::Sandboxed(Box::new(Sandboxed {
            allowed: allowed.collect(),
            engine: sandbox.engine,
            app_id: sandbox.app_id,
            instance_id: sandbox.instance_id,
        }))
    }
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

/// Whether the client may use globals of that group.
pub fn may(client: &Client, what: Capability) -> bool {
    match origin(client) {
        Origin::User => true,
        Origin::AgentSession => false,
        Origin::Sandboxed(sandbox) => sandbox.allowed.contains(&what),
    }
}

/// Whether the client may make input as if it were the user: a virtual keyboard or pointer, an input method.
pub fn may_make_input(client: &Client) -> bool {
    may(client, Capability::Input)
}

/// Whether the client is in a sandbox already, which must not make another (`security-context`).
pub fn is_sandboxed(client: &Client) -> bool {
    matches!(origin(client), Origin::Sandboxed(_))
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
