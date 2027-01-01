//! The i3 IPC server: one Unix socket, i3's wire format, i3's JSON replies and events, plus ri3's agent
//! messages. [`clients`] has the connections.

mod clients;

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use ri3_ipc::{EventType, MessageType, reply};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};

pub use clients::IpcClients;

use crate::state::Ri3;

/// Connections taken at once, so that a program that opens many does not hold up everything else.
const AT_ONCE: usize = 32;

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
            for _ in 0..AT_ONCE {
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

fn json(value: &impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("IPC reply serializes")
}

impl Ri3 {
    /// Builds and sends an event to every client subscribed to it, doing nothing when nobody subscribes.
    pub fn broadcast_with<T: serde::Serialize>(&mut self, event: EventType, build: impl FnOnce() -> T) {
        if !self.ipc_clients.has_subscribers(event) {
            return;
        }
        let payload = build();
        self.broadcast_json(event, &json(&payload));
    }

    /// Handles one request and returns the reply payload (the reply type equals the request type),
    /// or `None` when the reply will be sent asynchronously later.
    pub fn handle_ipc(&mut self, client: u64, message_type: u32, payload: &[u8]) -> Option<Vec<u8>> {
        self.needs_refresh = true;
        // What a client asks about or changes is the tree as it is, also in the middle of a drag.
        self.apply_put_off_layout();
        let reply = match MessageType::from_u32(message_type) {
            Some(MessageType::RunCommand) => json(&self.run_user_command(&String::from_utf8_lossy(payload))),
            Some(MessageType::GetTree) => self.tree.dump_tree_json(),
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
                let success = events.is_some_and(|events| self.ipc_clients.subscribe(client, events));
                if success {
                    self.tree.set_event_mask(self.ipc_clients.subscribed_mask());
                }
                json(&reply::Success { success })
            }
            Some(MessageType::SendTick) => {
                #[derive(serde::Serialize)]
                struct Tick<'a> {
                    first: bool,
                    payload: std::borrow::Cow<'a, str>,
                }
                self.broadcast_with(EventType::Tick, || Tick {
                    first: false,
                    payload: String::from_utf8_lossy(payload),
                });
                json(&reply::Success { success: true })
            }
            Some(MessageType::GetBarConfig) => self.bar_config_reply(&String::from_utf8_lossy(payload)),
            Some(MessageType::Ri3Agent) => return self.handle_agent_request(client, message_type, payload).map(|v| json(&v)),
            Some(MessageType::Ri3ScreenCast) => json(&self.handle_screencast_ipc(payload)),
            Some(MessageType::Ri3Screenshot) => json(&self.handle_screenshot_ipc(payload)),
            Some(MessageType::Ri3Shortcuts) => json(&self.handle_shortcuts_ipc(payload)),
            Some(MessageType::Ri3RemoteDesktop) => json(&self.handle_remote_desktop_ipc(payload)),
            Some(MessageType::Ri3InputCapture) => json(&self.handle_input_capture_ipc(payload)),
            Some(MessageType::Ri3Timings) => self.timings_reply(payload),
            Some(MessageType::Ri3Desktop) => json(&self.desktop_state()),
            Some(MessageType::Ri3Frames) => self.frames_reply(),
            Some(MessageType::Ri3HeadlessOutputs) => json(&self.headless_outputs_ipc(payload)),
            // SYNC is an X11 mechanism.
            Some(MessageType::Sync) | None => json(&reply::Success { success: false }),
        };
        Some(reply)
    }

    /// Sends an asynchronous JSON reply to an IPC client if it is still connected.
    pub fn reply_ipc(&mut self, client: u64, message_type: u32, reply: &serde_json::Value) {
        self.finish_deferred_ipc_reply(client, ri3_ipc::encode(message_type, &json(reply)).into());
    }
}
