//! Talking to ri3: the user's ri3 for session management, a session's ri3 for Computer Use actions.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ri3_ipc::MessageType;
use ri3_ipc::client::Client;
use serde_json::{Value, json};

/// Environment variable naming the session to act on when `--session` is not given.
pub const SESSION_ENV: &str = "RI3_AGENT_SESSION";

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("ri3")
}

pub fn session_socket(name: &str) -> PathBuf {
    runtime_dir().join(format!("agent-{name}.sock"))
}

fn send(client: &mut Client, request: &Value) -> Result<Value, String> {
    client
        .request_json::<Value>(MessageType::Ri3Agent, request.to_string().as_bytes())
        .map_err(|e| format!("ri3 did not answer: {e}"))
}

/// A request to the user's ri3 (found through `RI3SOCK`/`I3SOCK`).
pub fn to_main(request: Value) -> Result<Value, String> {
    let mut client = Client::connect_env().map_err(|e| format!("cannot reach ri3: {e}"))?;
    send(&mut client, &request)
}

/// A Computer Use request to the session `name`.
pub fn to_session(name: &str, request: Value) -> Result<Value, String> {
    let path = session_socket(name);
    let mut client = Client::connect(&path)
        .map_err(|e| format!("no agent session {name:?} ({e}); start it with `ri3-agent session start {name}`"))?;
    send(&mut client, &request)
}

/// Starts a session (or finds the running one) and waits until it accepts requests.
pub fn start(name: &str) -> Result<Value, String> {
    let reply = to_main(json!({ "action": "session_start", "name": name }))?;
    if reply["success"] != true {
        return Ok(reply);
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if Client::connect(session_socket(name)).is_ok() {
            return Ok(reply);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("session {name:?} did not come up within 15 s"))
}

pub fn decode_png(reply: &Value) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(reply["png"].as_str().unwrap_or(""))
        .map_err(|e| format!("bad image data: {e}"))
}

/// Default place for screenshot files: outside any project directory.
pub fn default_screenshot_path(session: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ri3-agent");
    let _ = std::fs::create_dir_all(&dir);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    dir.join(format!("{session}-{ms}.png"))
}
