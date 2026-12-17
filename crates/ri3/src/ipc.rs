//! The i3 IPC server: one Unix socket, i3's wire format, i3's JSON replies, plus ri3's agent messages.

use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use base64::Engine;
use ri3_ipc::{Decoder, MessageType, reply};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};

use crate::state::Ri3;

/// Creates the socket and serves it from the event loop. Returns its path.
pub fn listen(loop_handle: &LoopHandle<'static, Ri3>) -> io::Result<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = runtime.join("ri3");
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let path = dir.join(format!("ipc-socket.{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;

    loop_handle
        .insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, listener, state| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if let Err(err) = add_client(&state.loop_handle, stream) {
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

fn add_client(loop_handle: &LoopHandle<'static, Ri3>, stream: UnixStream) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    let mut decoder = Decoder::default();
    loop_handle
        .insert_source(Generic::new(stream, Interest::READ, Mode::Level), move |_, stream, state| {
            let mut stream: &UnixStream = stream;
            let mut buf = [0u8; 8192];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => return Ok(PostAction::Remove),
                    Ok(n) => decoder.push(&buf[..n]),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return Ok(PostAction::Remove),
                }
            }
            loop {
                let message = match decoder.next_message() {
                    Ok(Some(m)) => m,
                    Ok(None) => break,
                    Err(_) => return Ok(PostAction::Remove),
                };
                let (reply_type, payload) = state.handle_ipc(message.0, &message.1);
                // Replies are small except screenshots; write them out in one go.
                stream.set_nonblocking(false)?;
                let written = ri3_ipc::write_message(&mut stream, reply_type, &payload);
                stream.set_nonblocking(true)?;
                if written.is_err() {
                    return Ok(PostAction::Remove);
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(())
}

fn json(value: &impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("IPC reply serializes")
}

impl Ri3 {
    /// Handles one request and returns the reply's type and payload.
    pub fn handle_ipc(&mut self, message_type: u32, payload: &[u8]) -> (u32, Vec<u8>) {
        let reply = match MessageType::from_u32(message_type) {
            Some(MessageType::RunCommand) => json(&self.run_commands(&String::from_utf8_lossy(payload))),
            Some(MessageType::GetVersion) => json(&reply::Version {
                major: 4,
                minor: 25,
                patch: 1,
                human_readable: format!("4.25.1 (ri3 {})", env!("CARGO_PKG_VERSION")),
                loaded_config_file_name: String::new(),
            }),
            Some(MessageType::GetTree) => json(&self.tree.dump_tree()),
            Some(MessageType::GetWorkspaces) => json(&self.tree.workspaces_reply()),
            Some(MessageType::GetOutputs) => json(&self.tree.outputs_reply()),
            Some(MessageType::GetMarks) => json(&self.tree.marks_reply()),
            Some(MessageType::Ri3Agent) => json(&self.handle_agent_request(payload)),
            Some(_) => json(&reply::Success { success: false }),
            None => json(&reply::Success { success: false }),
        };
        (message_type, reply)
    }

    /// Runs an i3 command string. Placeholder until the tree executes commands: only `exec`, `nop` and `exit`.
    pub fn run_commands(&mut self, input: &str) -> Vec<reply::CommandResult> {
        let parse = ri3_config::parse_command(input);
        let mut results = Vec::new();
        for call in &parse.calls {
            match call.func {
                "cmd_criteria_init" | "cmd_criteria_add" | "cmd_criteria_match_windows" => continue,
                "cmd_exec" => {
                    if let Some(command) = call.str(1) {
                        self.spawn(command);
                    }
                    results.push(reply::CommandResult { success: true, ..Default::default() });
                }
                "cmd_nop" => results.push(reply::CommandResult { success: true, ..Default::default() }),
                "cmd_exit" => {
                    self.loop_signal.stop();
                    results.push(reply::CommandResult { success: true, ..Default::default() });
                }
                other => results.push(reply::CommandResult {
                    success: false,
                    error: Some(format!("{other} is not implemented yet")),
                    ..Default::default()
                }),
            }
        }
        if let Some(err) = parse.error {
            results.push(reply::CommandResult {
                success: false,
                parse_error: true,
                error: Some(err.message),
                input: Some(err.input),
                errorposition: Some(err.position),
            });
        }
        results
    }

    fn handle_agent_request(&mut self, payload: &[u8]) -> serde_json::Value {
        let request: serde_json::Value = match serde_json::from_slice(payload) {
            Ok(v) => v,
            Err(err) => return serde_json::json!({ "success": false, "error": format!("invalid JSON: {err}") }),
        };
        match request["action"].as_str() {
            Some("screenshot") => {
                let wanted = request["output"].as_str();
                let output = self.space.outputs().find(|o| wanted.is_none_or(|w| o.name() == w)).cloned();
                let Some(output) = output else {
                    return serde_json::json!({ "success": false, "error": "no such output" });
                };
                let (mut scene, backend) = self.scene();
                match backend.screenshot(&mut scene, &output) {
                    Ok(shot) => serde_json::json!({
                        "success": true,
                        "width": shot.width,
                        "height": shot.height,
                        "png": base64::engine::general_purpose::STANDARD.encode(shot.to_png()),
                    }),
                    Err(err) => serde_json::json!({ "success": false, "error": err }),
                }
            }
            other => serde_json::json!({ "success": false, "error": format!("unknown action {other:?}") }),
        }
    }
}
