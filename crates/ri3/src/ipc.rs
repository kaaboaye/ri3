//! The i3 IPC server: one Unix socket, i3's wire format, i3's JSON replies and events, plus ri3's agent
//! messages.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use ri3_ipc::{Decoder, EventType, MessageType, reply};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};

use crate::state::Ri3;

/// Connected IPC clients and the events each subscribed to.
#[derive(Default)]
pub struct IpcClients {
    next_id: u64,
    clients: HashMap<u64, IpcClient>,
}

struct IpcClient {
    /// A second handle on the connection, for writing events.
    stream: UnixStream,
    subscriptions: HashSet<u32>,
}

/// Creates the socket and serves it from the event loop. Returns its path.
pub fn listen(
    loop_handle: &LoopHandle<'static, Ri3>,
    explicit: Option<&Path>,
    process: u32,
) -> io::Result<PathBuf> {
    let dir = ri3_ipc::runtime_dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    remove_dead_sockets(&dir);
    let path = explicit.map(PathBuf::from).unwrap_or_else(|| dir.join(format!("ipc-socket.{process}")));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let file = SocketFile(path.clone());

    loop_handle
        .insert_source(Generic::new(listener, Interest::READ, Mode::Level), move |_, listener, state| {
            let _ = &file;
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if let Err(err) = state.add_ipc_client(stream) {
                            tracing::warn!(?err, "failed to add IPC client");
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) => {
                        tracing::warn!(?err, "IPC accept failed");
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(path)
}

/// The socket's file, deleted when ri3 stops serving it.
struct SocketFile(PathBuf);

impl Drop for SocketFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Deletes sockets a killed ri3 left behind, so whatever looks for `ipc-socket.*` finds running ones only.
fn remove_dead_sockets(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("ipc-socket.")) {
        let refused = UnixStream::connect(entry.path()).is_err_and(|err| err.kind() == io::ErrorKind::ConnectionRefused);
        if refused {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// `$XDG_RUNTIME_DIR/ri3`, where ri3 keeps its sockets.
/// Writes a whole message, temporarily blocking (replies and events are small except screenshots).
fn send(stream: &UnixStream, message_type: u32, payload: &[u8]) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let mut s = stream;
    let result = ri3_ipc::write_message(&mut s, message_type, payload);
    stream.set_nonblocking(true)?;
    result
}

fn json(value: &impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("IPC reply serializes")
}

impl Ri3 {
    fn add_ipc_client(&mut self, stream: UnixStream) -> io::Result<()> {
        stream.set_nonblocking(true)?;
        let id = self.ipc_clients.next_id;
        self.ipc_clients.next_id += 1;
        self.ipc_clients.clients.insert(id, IpcClient { stream: stream.try_clone()?, subscriptions: HashSet::new() });

        let mut decoder = Decoder::default();
        self.loop_handle
            .insert_source(Generic::new(stream, Interest::READ, Mode::Level), move |_, stream, state| {
                let mut reader: &UnixStream = stream;
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => {
                            state.ipc_clients.clients.remove(&id);
                            return Ok(PostAction::Remove);
                        }
                        Ok(n) => decoder.push(&buf[..n]),
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            state.ipc_clients.clients.remove(&id);
                            return Ok(PostAction::Remove);
                        }
                    }
                }
                loop {
                    let (message_type, payload) = match decoder.next_message() {
                        Ok(Some(m)) => m,
                        Ok(None) => break,
                        Err(_) => {
                            state.ipc_clients.clients.remove(&id);
                            return Ok(PostAction::Remove);
                        }
                    };
                    let reply = state.handle_ipc(id, message_type, &payload);
                    if send(stream, message_type, &reply).is_err() {
                        state.ipc_clients.clients.remove(&id);
                        return Ok(PostAction::Remove);
                    }
                    // i3 sends the first tick event right after a successful tick subscription.
                    if message_type == MessageType::Subscribe as u32 && state.is_subscribed(id, EventType::Tick) {
                        let tick = serde_json::json!({ "first": true, "payload": "" });
                        let _ = send(stream, EventType::Tick as u32, &json(&tick));
                    }
                }
                Ok(PostAction::Continue)
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(())
    }

    fn is_subscribed(&self, client: u64, event: EventType) -> bool {
        self.ipc_clients.clients.get(&client).is_some_and(|c| c.subscriptions.contains(&(event as u32)))
    }

    /// Sends an event to every client subscribed to it.
    pub fn broadcast(&mut self, event: EventType, payload: &serde_json::Value) {
        self.broadcast_json(event, &json(payload));
    }

    /// Sends an already serialized event to every client subscribed to it.
    pub fn broadcast_json(&mut self, event: EventType, bytes: &[u8]) {
        let mut dead = Vec::new();
        for (&id, client) in &self.ipc_clients.clients {
            if client.subscriptions.contains(&(event as u32)) && send(&client.stream, event as u32, bytes).is_err() {
                dead.push(id);
            }
        }
        for id in dead {
            self.ipc_clients.clients.remove(&id);
        }
    }

    /// Handles one request and returns the reply payload (the reply type equals the request type).
    pub fn handle_ipc(&mut self, client: u64, message_type: u32, payload: &[u8]) -> Vec<u8> {
        match MessageType::from_u32(message_type) {
            Some(MessageType::RunCommand) => json(&self.run_user_command(&String::from_utf8_lossy(payload))),
            Some(MessageType::GetTree) => json(&self.tree.dump_tree()),
            Some(MessageType::GetWorkspaces) => json(&self.tree.workspaces_reply()),
            Some(MessageType::GetOutputs) => json(&self.tree.outputs_reply()),
            Some(MessageType::GetMarks) => json(&self.tree.marks_reply()),
            Some(MessageType::GetVersion) => json(&reply::Version {
                major: 4,
                minor: 25,
                patch: 1,
                human_readable: format!("4.25.1 (ri3 {})", env!("CARGO_PKG_VERSION")),
                loaded_config_file_name: self
                    .config
                    .path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                docs: self.guide.as_ref().map(|p| p.display().to_string()),
            }),
            Some(MessageType::GetBindingModes) => {
                let mut modes = vec!["default".to_string()];
                modes.extend(self.config.config.modes.iter().map(|m| m.name.clone()).filter(|n| n != "default"));
                json(&modes)
            }
            Some(MessageType::GetBindingState) => json(&reply::BindingState { name: self.binding_mode.clone() }),
            Some(MessageType::GetConfig) => json(&reply::ConfigReply {
                config: self.config.raw.clone(),
                included_configs: self
                    .config
                    .files
                    .iter()
                    .map(|(path, raw)| reply::IncludedConfig {
                        path: path.display().to_string(),
                        raw_contents: raw.clone(),
                        variable_replaced_contents: raw.clone(),
                    })
                    .collect(),
            }),
            Some(MessageType::Subscribe) => {
                let names: Vec<String> = serde_json::from_slice(payload).unwrap_or_default();
                let events: Option<Vec<EventType>> = names.iter().map(|n| EventType::from_name(n)).collect();
                match (events, self.ipc_clients.clients.get_mut(&client)) {
                    (Some(events), Some(c)) => {
                        c.subscriptions.extend(events.into_iter().map(|e| e as u32));
                        json(&reply::Success { success: true })
                    }
                    _ => json(&reply::Success { success: false }),
                }
            }
            Some(MessageType::SendTick) => {
                let tick = serde_json::json!({ "first": false, "payload": String::from_utf8_lossy(payload) });
                self.broadcast(EventType::Tick, &tick);
                json(&reply::Success { success: true })
            }
            Some(MessageType::GetBarConfig) => self.bar_config_reply(&String::from_utf8_lossy(payload)),
            Some(MessageType::Ri3Agent) => json(&self.handle_agent_request(payload)),
            Some(MessageType::Ri3ScreenCast) => json(&self.handle_screencast_ipc(payload)),
            Some(MessageType::Ri3Timings) => self.timings_reply(payload),
            // SYNC is an X11 mechanism.
            Some(MessageType::Sync) | None => json(&reply::Success { success: false }),
        }
    }
}
