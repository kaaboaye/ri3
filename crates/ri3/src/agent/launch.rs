//! Programs an agent starts with `launch`, and what became of them: the windows that opened since, and for one that
//! failed its exit status and what it said. ri3 never waits; `ri3-agent` asks again for a moment.

use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::{Failure, error};
use crate::state::Ri3;

/// So much of the end of a program's output is kept.
const OUTPUT: usize = 4096;
/// A program that ended may have left its last words in the pipe.
const LAST_WORDS: Duration = Duration::from_millis(100);
/// Agents ask about what they started last.
const REMEMBERED: usize = 16;

#[derive(Default)]
pub struct Launches {
    last_id: u64,
    launches: VecDeque<Launch>,
}

struct Launch {
    id: u64,
    /// Containers that were there before.
    windows: HashSet<u64>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    output: VecDeque<u8>,
    /// Nothing can write to the output anymore: whatever the command started has ended too, or went into the background
    /// for good.
    silent: bool,
    /// The exit status, by the shells' convention 128 and more for signals.
    status: Option<i32>,
}

/// Follows a program: passes its output on to ri3's log and keeps the end.
fn follow(mut child: Child, mut output: std::io::PipeReader) -> Arc<Mutex<State>> {
    let state = Arc::<Mutex<State>>::default();
    let reader = state.clone();
    let (end, ended) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(n @ 1..) = output.read(&mut buffer) {
            ri3_keeper::log::stderr().line(&buffer[..n]);
            let mut state = reader.lock().unwrap();
            state.output.extend(&buffer[..n]);
            let excess = state.output.len().saturating_sub(OUTPUT);
            state.output.drain(..excess);
        }
        reader.lock().unwrap().silent = true;
        drop(end);
    });
    let waiter = state.clone();
    std::thread::spawn(move || {
        use std::os::unix::process::ExitStatusExt;
        let status = child.wait().map_or(-1, |s| s.code().or_else(|| s.signal().map(|n| 128 + n)).unwrap_or(-1));
        let _ = ended.recv_timeout(LAST_WORDS);
        waiter.lock().unwrap().status = Some(status);
    });
    state
}

impl Ri3 {
    /// Starts `command` with the shell. The reply has a number to ask [`Ri3::launch_status`] for.
    pub(super) fn launch(&mut self, command: &str) -> Result<Value, Failure> {
        let failed = |err: std::io::Error| Failure::new("command_failed", format!("cannot start it: {err}"));
        let pipe = || -> std::io::Result<_> {
            let (reader, writer) = std::io::pipe()?;
            Ok((reader, writer.try_clone()?, writer))
        };
        let (reader, stdout, stderr) = pipe().map_err(failed)?;
        let mut process = self.session_command(command);
        process.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
        let child = process.spawn().map_err(failed)?;
        // Its ends of the pipe are the program's alone, or it would never be silent.
        drop(process);
        let launches = &mut self.agent.launches;
        launches.last_id += 1;
        let id = launches.last_id;
        launches.launches.truncate(REMEMBERED - 1);
        let windows = self.tree.all_windows().into_iter().map(|con| con.0).collect();
        launches.launches.push_front(Launch { id, windows, state: follow(child, reader) });
        Ok(json!({ "success": true, "launch": id }))
    }

    pub(super) fn launch_status(&mut self, id: Option<u64>) -> Value {
        let protected = self.protected(&serde_json::Value::Null);
        let Some(launch) = self.agent.launches.launches.iter().find(|l| Some(l.id) == id) else {
            return error("not_found", "no such launch");
        };
        // Those that have something to show, or the next screenshot would be too early.
        let has_drawn = |id: u64| {
            let window = self.tree.get(ri3_tree::ConId(id)).window.as_ref();
            window.is_some_and(|w| w.x11_id.is_some() || w.id.is_some_and(|id| self.windows.has_content(id)))
        };
        let mut windows = self.windows_list(false, &protected);
        windows.retain(|window| window["id"].as_u64().is_some_and(|id| !launch.windows.contains(&id) && has_drawn(id)));
        let state = launch.state.lock().unwrap();
        let output: Vec<u8> = state.output.iter().copied().collect();
        json!({
            "success": true,
            "windows": windows,
            "exit_status": state.status,
            "background": state.status.is_some() && !state.silent,
            "output": String::from_utf8_lossy(&output),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(command: &str) -> Arc<Mutex<State>> {
        let (reader, writer) = std::io::pipe().unwrap();
        let child = {
            let mut process = Command::new("sh");
            process.args(["-c", command]).stderr(writer.try_clone().unwrap()).stdout(writer);
            process.spawn().unwrap()
        };
        let state = follow(child, reader);
        while state.lock().unwrap().status.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        state
    }

    #[test]
    fn the_end_of_the_output_is_kept() {
        let state = run("seq 10000; echo done >&2; exit 3");
        let mut state = state.lock().unwrap();
        assert_eq!((state.status, state.silent, state.output.len()), (Some(3), true, OUTPUT));
        assert!(state.output.make_contiguous().ends_with(b"\n10000\ndone\n"));
    }

    #[test]
    fn a_command_in_the_background_goes_on() {
        let state = run("sleep 1 &");
        let state = state.lock().unwrap();
        assert_eq!((state.status, state.silent), (Some(0), false));
    }
}
