//! Talking to ri3: the user's ri3 for session management, a session's ri3 for Computer Use actions.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ri3_ipc::{MessageType, runtime_dir};
use ri3_ipc::client::Client;
use serde_json::{Value, json};

thread_local! {
    /// Persistent IPC connections, reused across MCP calls and actions in a batch.
    static POOL: RefCell<Pool> = RefCell::new(Pool::default());
}

#[derive(Default)]
struct Pool {
    main: Option<Client>,
    sessions: HashMap<String, Client>,
}

/// Drops any cached connection to session `name` (e.g. when starting or stopping it).
pub fn disconnect(name: &str) {
    POOL.with(|pool| {
        pool.borrow_mut().sessions.remove(name);
    });
}

/// Environment variable naming the session to act on when `--session` is not given.
pub const SESSION_ENV: &str = "RI3_AGENT_SESSION";

pub fn session_socket(name: &str) -> PathBuf {
    runtime_dir().join(format!("agent-{name}.sock"))
}

/// Why something did not work: a code for programs (see docs/for-agents.md) and a message for people.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
}

impl Failure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Failure {
        Failure { code, message: message.into() }
    }

    /// As a reply of ri3's.
    pub fn reply(&self) -> Value {
        json!({ "success": false, "error": self.message, "code": self.code })
    }
}

/// Messages about the request itself.
impl From<&str> for Failure {
    fn from(message: &str) -> Failure {
        Failure::new("invalid_params", message)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub type Reply = Result<Value, Failure>;

enum SendError {
    /// Writing to the socket failed before the server received the request; safe to reconnect and retry.
    Write(std::io::Error),
    /// Reading or parsing the reply failed after the request was written; must not retry mutating actions.
    Read(Failure),
}

fn send(client: &mut Client, request: &Value) -> Result<Value, SendError> {
    let started = crate::timings::enabled().then(Instant::now);
    let payload = request.to_string();
    client.send(MessageType::Ri3Agent as u32, payload.as_bytes()).map_err(SendError::Write)?;
    let raw = client
        .recv()
        .map_err(|e| SendError::Read(Failure::new("no_ri3", format!("ri3 did not answer: {e}"))))?;
    let mut reply: Value = serde_json::from_slice(&raw)
        .map_err(|e| SendError::Read(Failure::new("no_ri3", format!("ri3 sent invalid JSON: {e}"))))?;
    let compositor_timings = reply.as_object_mut().and_then(|o| o.remove("_timings"));
    if let Some(started) = started {
        let is_image = matches!(request["action"].as_str(), Some("screenshot" | "zoom"));
        crate::timings::add_ipc(started.elapsed(), compositor_timings.as_ref(), is_image);
    }
    // ri3 from before codes.
    if reply["success"] == false && reply.get("code").is_none() {
        reply["code"] = json!("failed");
    }
    Ok(reply)
}

fn send_fresh(client: &mut Client, request: &Value) -> Reply {
    send(client, request).map_err(|err| match err {
        SendError::Write(e) => Failure::new("no_ri3", format!("ri3 did not answer: {e}")),
        SendError::Read(f) => f,
    })
}

fn connect_main() -> Result<Client, Failure> {
    let connect_started = crate::timings::enabled().then(Instant::now);
    let client = Client::connect_env().map_err(|e| Failure::new("no_ri3", format!("cannot reach ri3: {e}")))?;
    if let Some(started) = connect_started {
        crate::timings::add_connect(started.elapsed());
    }
    Ok(client)
}

fn connect_session(name: &str) -> Result<Client, Failure> {
    let connect_started = crate::timings::enabled().then(Instant::now);
    // Inside a session this is a link, whose own path may be too long for a socket.
    let path = session_socket(name);
    let client = path.canonicalize().and_then(Client::connect);
    let client = client.map_err(|e| Failure::new("no_session", format!("no agent session {name:?} runs ({e})")))?;
    if let Some(started) = connect_started {
        crate::timings::add_connect(started.elapsed());
    }
    Ok(client)
}

/// A request to the user's ri3 (found through `RI3SOCK`/`I3SOCK`).
pub fn to_main(request: Value) -> Reply {
    let cached = POOL.with(|pool| pool.borrow_mut().main.take());
    if let Some(mut client) = cached {
        match send(&mut client, &request) {
            Ok(reply) => {
                POOL.with(|pool| pool.borrow_mut().main = Some(client));
                return Ok(reply);
            }
            Err(SendError::Write(_)) => {} // dead pooled socket: reconnect once
            Err(SendError::Read(f)) => return Err(f),
        }
    }
    let mut client = connect_main()?;
    let reply = send_fresh(&mut client, &request)?;
    POOL.with(|pool| pool.borrow_mut().main = Some(client));
    Ok(reply)
}

/// A Computer Use request to the session `name`.
pub fn to_session(name: &str, request: Value) -> Reply {
    let cached = POOL.with(|pool| pool.borrow_mut().sessions.remove(name));
    if let Some(mut client) = cached {
        match send(&mut client, &request) {
            Ok(reply) => {
                POOL.with(|pool| pool.borrow_mut().sessions.insert(name.to_string(), client));
                return Ok(reply);
            }
            Err(SendError::Write(_)) => {} // dead pooled socket: reconnect once
            Err(SendError::Read(f)) => return Err(f),
        }
    }
    let mut client = connect_session(name)?;
    let reply = send_fresh(&mut client, &request)?;
    POOL.with(|pool| pool.borrow_mut().sessions.insert(name.to_string(), client));
    Ok(reply)
}

/// How long a session may take to start or to stop. Its apps get a few seconds to finish.
const PATIENCE: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);

/// Starts a session (or finds the running one) and waits until it accepts requests.
pub fn start(name: &str) -> Reply {
    disconnect(name);
    let deadline = Instant::now() + PATIENCE;
    let mut reply = to_main(json!({ "action": "session_start", "name": name }))?;
    while reply["stopping"] == true && Instant::now() < deadline {
        std::thread::sleep(POLL);
        reply = to_main(json!({ "action": "session_start", "name": name }))?;
    }
    if reply["success"] != true {
        return Ok(reply);
    }
    while Client::connect(session_socket(name)).is_err() {
        if find(name)?.is_none() {
            return Err(Failure::new("failed", format!("session {name:?} ended at once; ri3's log says why")));
        }
        if Instant::now() >= deadline {
            return Err(Failure::new("timeout", format!("session {name:?} did not come up within {} s", PATIENCE.as_secs())));
        }
        std::thread::sleep(POLL);
    }
    // Its window is there a moment later.
    let window_deadline = Instant::now() + Duration::from_secs(2);
    while reply["workspace"].is_null() && Instant::now() < window_deadline {
        reply["workspace"] = find(name)?.map_or(Value::Null, |session| session["workspace"].clone());
        std::thread::sleep(POLL);
    }
    Ok(reply)
}

/// Stops a session and waits until everything in it has ended.
pub fn stop(name: &str) -> Reply {
    disconnect(name);
    let reply = to_main(json!({ "action": "session_stop", "name": name }))?;
    let deadline = Instant::now() + PATIENCE;
    while reply["success"] == true && find(name)?.is_some() {
        if Instant::now() >= deadline {
            return Err(Failure::new("timeout", format!("session {name:?} is still stopping")));
        }
        std::thread::sleep(POLL);
    }
    Ok(reply)
}

/// A running session as the user's ri3 describes it.
fn find(name: &str) -> Result<Option<Value>, Failure> {
    let list = to_main(json!({ "action": "session_list" }))?;
    Ok(list["sessions"].as_array().into_iter().flatten().find(|session| session["name"] == name).cloned())
}

pub fn decode_png(reply: &Value) -> Result<Vec<u8>, Failure> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(reply["png"].as_str().unwrap_or(""))
        .map_err(|e| Failure::new("failed", format!("bad image data: {e}")))
}

/// Default place for screenshot files: outside any project directory.
pub fn default_screenshot_path(session: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ri3-agent");
    let _ = std::fs::create_dir_all(&dir);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    dir.join(format!("{session}-{ms}.png"))
}
