//! Tailscale: its state from tailscaled's own socket, which every user may read, and switching it with the `tailscale`
//! program, which only works for root and for the user tailscaled was told about (`tailscale set --operator=USER`). For
//! others polkit asks for a password, in a window of its own: once for this change, or for the right to change it always.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel, Sender};

const SOCKET: &str = "/var/run/tailscale/tailscaled.sock";
/// `tailscale up` waits forever for somebody to sign in.
const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tailscale {
    pub state: State,
    /// Changes need no password.
    pub allowed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Connected,
    Connecting,
    Off,
    /// Nobody has signed in, or an administrator has to approve this computer.
    SignedOut,
}

/// What the user wants, and how far polkit is asked for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// As the user, who has the right to.
    Switch(bool),
    /// As root, for this time.
    SwitchOnce(bool),
    /// Gives the user the right, and switches.
    AllowAndSwitch(bool),
    /// Gives the user the right, or takes it back.
    Allow(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The password window was closed.
    Cancelled,
    Denied,
    /// Nothing can ask for a password here.
    NoAgent,
    Failed,
}

pub enum Event {
    /// `None` without tailscaled.
    State(Option<Tailscale>),
    Done(Result<(), Refusal>),
}

/// Where to look: real paths, or a test's.
fn socket() -> PathBuf {
    std::env::var_os("RI3_TAILSCALE_SOCKET").map_or_else(|| SOCKET.into(), PathBuf::from)
}

fn user() -> String {
    std::env::var("USER").unwrap_or_default()
}

fn find(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(program)).find(|path| path.is_file())
}

fn request(path: &str) -> std::io::Result<UnixStream> {
    let mut stream = UnixStream::connect(socket())?;
    // In one piece.
    stream.write_all(format!("GET /localapi/v0/{path} HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\r\n").as_bytes())?;
    Ok(stream)
}

/// The JSON tailscaled answers with.
fn get(path: &str) -> Option<Value> {
    let mut stream = request(path).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).ok()?;
    let body = answer.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    answer.starts_with(b"HTTP/1.").then(|| serde_json::from_slice(&answer[body..]).ok())?
}

fn parse(status: &Value, prefs: &Value, user: &str, root: bool) -> Option<Tailscale> {
    let state = match status["BackendState"].as_str()? {
        "Running" => State::Connected,
        "Starting" => State::Connecting,
        "Stopped" => State::Off,
        // Just started.
        "NoState" => State::Connecting,
        _ => State::SignedOut,
    };
    let operator = prefs["OperatorUser"].as_str().unwrap_or("");
    Some(Tailscale { state, allowed: root || (!user.is_empty() && operator == user) })
}

fn read() -> Option<Tailscale> {
    let status = get("status?peers=false")?;
    let prefs = get("prefs").unwrap_or_default();
    parse(&status, &prefs, &user(), rustix::process::geteuid().is_root())
}

/// Follows Tailscale's state while the panel is open. Ends when dropped.
pub struct Watch {
    stream: Option<UnixStream>,
}

impl Watch {
    pub fn start(events: Sender<Event>) -> Watch {
        // 2: what the state is now, then each change.
        let stream = request("watch-ipn-bus?mask=2").ok();
        let reader = stream.as_ref().and_then(|s| s.try_clone().ok());
        let run = move || {
            let _ = events.send(Event::State(read()));
            let Some(reader) = reader else { return };
            let changes = |line: &String| serde_json::from_str::<Value>(line).is_ok_and(|v| !v["State"].is_null() || !v["Prefs"].is_null());
            for _ in BufReader::new(reader).lines().map_while(Result::ok).filter(changes) {
                if events.send(Event::State(read())).is_err() {
                    return;
                }
            }
        };
        let _ = std::thread::Builder::new().name("tailscale".into()).spawn(run);
        Watch { stream }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(stream) = &self.stream {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

pub fn channel() -> (Sender<Event>, Channel<Event>) {
    channel::channel()
}

/// What polkit's `pkexec` says when it does not run the program.
fn refusal(code: Option<i32>, error: &str) -> Refusal {
    match code {
        Some(126) => Refusal::Cancelled,
        _ if error.contains("No authentication agent") => Refusal::NoAgent,
        Some(127) => Refusal::Denied,
        _ => Refusal::Failed,
    }
}

fn run(mut command: Command, patience: Option<Duration>) -> Result<(), Refusal> {
    let command = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|_| Refusal::Failed)?;
    if let Some(patience) = patience {
        let end = Instant::now() + patience;
        while let Ok(None) = child.try_wait() {
            if Instant::now() > end {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let output = child.wait_with_output().map_err(|_| Refusal::Failed)?;
    if output.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    eprintln!("ri3-bar: tailscale: {}", error.trim());
    Err(refusal(output.status.code(), &error))
}

fn change(change: Change) -> Result<(), Refusal> {
    let tailscale = find("tailscale").ok_or(Refusal::Failed)?;
    let own = |args: &[&str]| {
        let mut command = Command::new(&tailscale);
        command.args(args);
        run(command, Some(PATIENCE))
    };
    let as_root = |args: &[&str]| {
        let mut command = Command::new(find("pkexec").ok_or(Refusal::NoAgent)?);
        // Without the agent for terminals, which would wait for a terminal nobody sees.
        command.arg("--disable-internal-agent").arg(&tailscale).args(args);
        run(command, None)
    };
    let word = |on| if on { "up" } else { "down" };
    let operator = format!("--operator={}", user());
    match change {
        Change::Switch(on) => own(&[word(on)]),
        Change::SwitchOnce(on) => as_root(&[word(on)]),
        Change::AllowAndSwitch(on) => as_root(&["set", &operator]).and_then(|()| own(&[word(on)])),
        Change::Allow(true) => as_root(&["set", &operator]),
        Change::Allow(false) => own(&["set", "--operator="]),
    }
}

/// Carries out `what` on a thread, as it may wait for a password.
pub fn start(what: Change, events: Sender<Event>) {
    let run = move || {
        let _ = events.send(Event::Done(change(what)));
        let _ = events.send(Event::State(read()));
    };
    let _ = std::thread::Builder::new().name("tailscale".into()).spawn(run);
}

/// What to run in a terminal where nothing can ask for a password.
pub fn by_hand() -> String {
    format!("sudo tailscale set --operator={}", user())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn states_and_rights() {
        let parsed = |state: &str, operator: &str| parse(&json!({ "BackendState": state }), &json!({ "OperatorUser": operator }), "ann", false);
        assert_eq!(parsed("Running", ""), Some(Tailscale { state: State::Connected, allowed: false }));
        assert_eq!(parsed("Stopped", "ann"), Some(Tailscale { state: State::Off, allowed: true }));
        assert_eq!(parsed("Starting", "bob"), Some(Tailscale { state: State::Connecting, allowed: false }));
        assert_eq!(parsed("NeedsLogin", "").map(|t| t.state), Some(State::SignedOut));
        assert!(parse(&json!({ "BackendState": "Running" }), &Value::Null, "", true).unwrap().allowed);
        assert!(!parse(&json!({ "BackendState": "Running" }), &json!({ "OperatorUser": "" }), "", false).unwrap().allowed);
        assert_eq!(parse(&Value::Null, &Value::Null, "ann", false), None);
    }

    #[test]
    fn what_pkexec_says() {
        assert_eq!(refusal(Some(126), "Error executing command as another user: Request dismissed"), Refusal::Cancelled);
        assert_eq!(refusal(Some(127), "Error executing command as another user: Not authorized"), Refusal::Denied);
        assert_eq!(refusal(Some(127), "Error executing command as another user: No authentication agent found."), Refusal::NoAgent);
        assert_eq!(refusal(Some(1), "backend error"), Refusal::Failed);
        assert_eq!(refusal(None, ""), Refusal::Failed);
    }
}
