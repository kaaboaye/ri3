//! Agent sessions as the user's ri3 sees them: starting, listing and stopping them, and where their windows are.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use ri3_ipc::runtime_dir;
use ri3_tree::ConId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smithay::reexports::rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay::reexports::rustix::process::{
    Pid, PidfdFlags, Signal, kill_process, kill_process_group, pidfd_open, pidfd_send_signal,
};

use super::{APP_ID, error, session_dir, session_of_title, session_socket, supervisor};
use crate::state::Ri3;

/// A session that takes longer to end is killed. Its first process does not let its apps take that long.
const END: Duration = Duration::from_secs(20);

struct Session {
    socket: PathBuf,
    /// Its first process, and process group.
    pid: u32,
    /// Not for sessions the previous ri3 started.
    child: Option<Child>,
    /// Its first process ends it in order. Sessions started by a ri3 from before that have to be killed.
    supervised: bool,
    stopping: bool,
}

/// A session as the next ri3 finds it after a restart.
#[derive(Serialize, Deserialize)]
pub struct SavedSession {
    name: String,
    /// Only for an older ri3, which insists on it.
    #[serde(default)]
    workspace: String,
    socket: PathBuf,
    pid: u32,
    #[serde(default)]
    supervised: bool,
}

impl Session {
    fn is_running(&mut self) -> bool {
        match &mut self.child {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => std::path::Path::new(&format!("/proc/{}", self.pid)).exists(),
        }
    }

    /// Whether its first process is on its way out: its main thread ended (it was killed, or crashed), and with it all
    /// that the session started, while its other threads have not yet. Until they have, it cannot be waited for and
    /// counts as running, but it is no session anymore: a new one has to wait for it.
    fn is_ending(&self) -> bool {
        std::fs::read_to_string(format!("/proc/{}/stat", self.pid)).is_ok_and(|stat| has_ended(&stat))
    }

    /// Asks the session to end. It is gone once [`Session::is_running`] says so.
    fn stop(&mut self) {
        if std::mem::replace(&mut self.stopping, true) {
            return;
        }
        let Some(pid) = Pid::from_raw(self.pid as i32) else { return };
        if !self.supervised {
            let _ = kill_process_group(pid, Signal::TERM);
            let _ = std::fs::remove_file(&self.socket);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(2));
                let _ = kill_process_group(pid, Signal::KILL);
            });
            return;
        }
        let _ = kill_process(pid, Signal::TERM);
        if let Ok(process) = pidfd_open(pid, PidfdFlags::empty()) {
            std::thread::spawn(move || {
                let timeout = Timespec { tv_sec: END.as_secs() as i64, tv_nsec: 0 };
                if poll(&mut [PollFd::new(&process, PollFlags::IN)], Some(&timeout)) == Ok(0) {
                    tracing::warn!("an agent session does not end, killing it");
                    let _ = pidfd_send_signal(&process, Signal::KILL);
                }
            });
        }
    }
}

#[derive(Default)]
pub struct Sessions {
    sessions: HashMap<String, Session>,
}

impl Sessions {
    /// The first process of every session.
    pub fn pids(&self) -> Vec<u32> {
        self.sessions.values().map(|s| s.pid).collect()
    }

    pub fn save(&self) -> Vec<SavedSession> {
        let save = |(name, s): (&String, &Session)| SavedSession {
            name: name.clone(),
            workspace: String::new(),
            socket: s.socket.clone(),
            pid: s.pid,
            supervised: s.supervised,
        };
        self.sessions.iter().map(save).collect()
    }

    /// Takes over the sessions of the previous ri3.
    pub fn adopt(&mut self, saved: Vec<SavedSession>) {
        for SavedSession { name, workspace: _, socket, pid, supervised } in saved {
            self.sessions.insert(name, Session { socket, pid, child: None, supervised, stopping: false });
        }
    }

    /// Stops every session (when ri3 exits). Those go on ending without it.
    pub fn stop_all(&mut self) {
        self.sessions.values_mut().for_each(Session::stop);
    }

    /// Forgets sessions that ended; those that are ending count as stopping.
    fn reap(&mut self) {
        self.sessions.retain(|_, s| s.is_running());
        for session in self.sessions.values_mut().filter(|s| !s.stopping && s.is_ending()) {
            session.stopping = true;
        }
    }
}

/// Whether the main thread of a process ended, from its `/proc/PID/stat`: a zombie, also while other threads of it still
/// run. Its name is in parentheses and may have any of them.
fn has_ended(stat: &str) -> bool {
    let state = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next());
    matches!(state, Some("Z" | "X"))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

impl Ri3 {
    pub(super) fn handle_session_request(&mut self, action: &str, request: &Value) -> Value {
        self.sessions.reap();
        let name = request["name"].as_str().unwrap_or("");
        match action {
            "session_list" => {
                let list: Vec<Value> = self.sessions.sessions.iter().map(|(name, s)| self.describe_session(name, s)).collect();
                json!({ "success": true, "sessions": list })
            }
            "session_start" if !valid_name(name) => error("invalid_params", "session names are 1-64 characters of A-Z a-z 0-9 - _ ."),
            "session_start" => match self.sessions.sessions.get(name) {
                Some(s) if s.stopping => {
                    let mut reply = error("session_stopping", format!("the session {name:?} is still stopping; try again in a moment"));
                    reply["stopping"] = json!(true);
                    reply
                }
                Some(s) => {
                    let mut reply = self.describe_session(name, s);
                    reply["success"] = json!(true);
                    reply["existing"] = json!(true);
                    reply
                }
                None => match self.start_session(name) {
                    Ok(socket) => json!({ "success": true, "name": name, "socket": socket }),
                    Err(err) => error("failed", err),
                },
            },
            "session_stop" => match self.sessions.sessions.get_mut(name) {
                Some(s) => {
                    s.stop();
                    json!({ "success": true })
                }
                None => error("not_found", format!("no session called {name:?}")),
            },
            _ => unreachable!("only called for these"),
        }
    }

    /// The session with the workspace its window is on, once it has one.
    fn describe_session(&self, name: &str, session: &Session) -> Value {
        let workspace = self.session_window(name).and_then(|con| self.tree.workspace_of(con));
        let workspace = workspace.map(|ws| self.tree.get(ws).name().to_string());
        let mut reply = json!({ "name": name, "workspace": workspace, "socket": session.socket });
        if session.stopping {
            reply["stopping"] = json!(true);
        }
        reply
    }

    fn session_window(&self, name: &str) -> Option<ConId> {
        self.tree.all_windows().into_iter().find(|con| {
            let window = self.tree.get(*con).window.as_ref();
            window.is_some_and(|w| w.class.as_deref() == Some(APP_ID) && w.title.as_deref().and_then(session_of_title) == Some(name))
        })
    }

    /// Starts a session; its window opens in this ri3 like any other, but without taking the focus.
    fn start_session(&mut self, name: &str) -> Result<PathBuf, String> {
        // The session needs a bus of its own. Without it, portals (file chooser) would show up in the user's session, so
        // there is no fallback.
        if !which("dbus-daemon") {
            return Err("agent sessions need dbus-daemon (package dbus)".into());
        }
        // Sockets have short paths. This is the longest one that every session has, with the highest process id.
        if session_dir(name).join(super::display_name(4_194_304)).as_os_str().len() > 107 {
            return Err(format!("the name {name:?} is too long for a session here"));
        }
        let socket = session_socket(name);
        let _ = std::fs::remove_file(&socket);
        let exe = crate::program().map_err(|e| format!("cannot find the ri3 binary: {e}"))?;
        let display = runtime_dir().parent().map(|dir| dir.join(&self.socket_name)).unwrap_or_default();
        let mut cmd = Command::new(exe);
        cmd.arg("--agent-session").arg(name).arg("--ipc-socket").arg(&socket).env("WAYLAND_DISPLAY", display);
        if !self.xwayland.wanted {
            cmd.arg("--no-xwayland");
        }
        // Signals from a terminal ri3 runs in are not for the session.
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let child = cmd.stdin(Stdio::null()).spawn().map_err(|e| format!("failed to start the session: {e}"))?;
        let session =
            Session { socket: socket.clone(), pid: child.id(), child: Some(child), supervised: true, stopping: false };
        self.sessions.sessions.insert(name.to_string(), session);
        self.save_soon();
        Ok(socket)
    }

    /// Removes what is left of sessions that were killed.
    pub fn clean_up_sessions(&self) {
        if self.agent_name.is_none() {
            supervisor::remove_dead_sessions();
        }
    }
}

fn which(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|p| p.join(program).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_whose_main_thread_ended_has_ended() {
        assert!(has_ended("4242 (ri3-supervisor) Z 74 4242 4242 0 -1 4227276"));
        assert!(has_ended("4242 (a) b) X 74"));
        assert!(!has_ended("4242 (ri3 (Z) x) S 74 4242"));
        assert!(!has_ended("4242 (ri3-supervisor) S 74 4242 4242 0 -1 4227276"));
        assert!(!has_ended(""));
    }

    /// A session whose first process was killed: its main thread is gone, and with it what it started, but another thread
    /// lives on for a moment, during which the process cannot be waited for. A new session of that name has to wait.
    #[test]
    fn a_session_whose_first_process_is_ending_is_stopping() {
        let script = "import ctypes, threading, time\n\
                      threading.Thread(target=time.sleep, args=(1.5,)).start()\n\
                      ctypes.CDLL(None).pthread_exit(None)";
        let child = Command::new("python3").args(["-c", script]).spawn().unwrap();
        let pid = child.id();
        let session = Session { socket: PathBuf::new(), pid, child: Some(child), supervised: true, stopping: false };
        let mut sessions = Sessions::default();
        sessions.sessions.insert("ending".into(), session);
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| has_ended(&stat)) {
            assert!(std::time::Instant::now() < deadline, "the main thread does not end");
            std::thread::sleep(Duration::from_millis(10));
        }
        sessions.reap();
        assert!(sessions.sessions["ending"].stopping, "an ending session is stopping, not running");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !sessions.sessions.is_empty() {
            assert!(std::time::Instant::now() < deadline, "the session is not forgotten once it ended");
            std::thread::sleep(Duration::from_millis(50));
            sessions.reap();
        }
    }

    #[test]
    fn understands_what_older_versions_saved() {
        let old = r#"[{"name":"a","workspace":"11: a","socket":"/run/a.sock","pid":7}]"#;
        let saved: Vec<SavedSession> = serde_json::from_str(old).unwrap();
        assert!(!saved[0].supervised);
        // And they understand this one.
        assert!(serde_json::to_string(&saved).unwrap().contains(r#""workspace":"#));
    }
}
