//! `type` with `from_command`: what a program prints is typed into the window that had the focus when the agent asked,
//! without the agent seeing it, e.g. `op read op://…`. The program runs here, with the agent's environment and without a shell, so it can ask the
//! user, e.g. for approval in the 1Password app. What it printed is never in a reply.

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::session::{Failure, Reply, to_session};

/// How long the program may take (the user may have to approve), and how much it may print.
const TIME: f64 = 120.0;
const OUTPUT: u64 = 64 * 1024;
const POLL: Duration = Duration::from_millis(50);

/// Bytes that are wiped when they are no longer needed.
struct Secret(Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

pub fn type_output(session: &str, params: &Value) -> Reply {
    if params.get("text").is_some() {
        return Err("type takes text or from_command, not both".into());
    }
    let command: Option<Vec<&str>> = params["from_command"].as_array().and_then(|a| a.iter().map(Value::as_str).collect());
    let Some((program, arguments)) = command.as_deref().and_then(<[&str]>::split_first) else {
        return Err("from_command is a program and its arguments: [\"op\", \"read\", \"op://…\"]".into());
    };
    let status = to_session(session, json!({ "action": "status" }))?;
    if status["success"] != true {
        return Ok(status);
    }
    if status["user_in_control"] == true {
        return Err(Failure::new("user_in_control", "the user is in control of the session; nothing was typed"));
    }
    let Some(window) = status["focused"]["id"].as_u64() else {
        return Err(Failure::new("focus_changed", "no window has the focus; nothing was typed"));
    };
    let timeout = Duration::from_secs_f64(params["timeout"].as_f64().unwrap_or(TIME).clamp(0.0, 3600.0));
    let output = run(program, arguments, timeout)?;
    let text = std::str::from_utf8(&output.0)
        .map_err(|_| Failure::new("command_failed", "its output is not text; nothing was typed"))?;
    // `op read` and the like end with a line end, which would press Return.
    let text = text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(text);
    if text.is_empty() {
        return Err(Failure::new("command_failed", "it printed nothing; nothing was typed"));
    }
    let mut reply = crate::actions::type_into_window(session, text, window, params)?;
    if reply["success"] != true && reply.get("error").is_some() {
        // The message may quote the text.
        reply["error"] = json!("the command's output could not be typed, or only part of it (see code)");
    }
    Ok(reply)
}

/// Runs the program and returns what it printed. Its own errors are not passed on: they may quote what it read.
///
/// It runs in a process group of its own, and all of it has `timeout`: the program to end, and its output to end too.
/// What it leaves running in its group could keep the output open, so that goes when it ends; past the time, the whole
/// group goes. The output is read here, between looks at the program (`poll`), so nothing is left reading it once this
/// returns: its end of the pipe closes with it, also when something that left the group still holds the other end.
fn run(program: &str, arguments: &[&str], timeout: Duration) -> Result<Secret, Failure> {
    let deadline = Instant::now() + timeout;
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|err| Failure::new("command_failed", format!("cannot start {program}: {}; nothing was typed", err.kind())))?;
    let group = child.id() as i32;
    // Safety: a plain system call; the group is the program's own (its id is not reused while any member lives).
    let end_group = || unsafe {
        libc::kill(-group, libc::SIGKILL);
    };
    let mut stdout = child.stdout.take().expect("piped");
    // Room for all it may print, so that the output is never moved, leaving a copy behind; and a buffer that is wiped.
    let mut output = Secret(Vec::with_capacity(OUTPUT as usize + 1));
    let mut buffer = Secret(vec![0; 4096]);
    let mut status = None;
    let mut open = true;
    let failure = loop {
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(ended)) => {
                    status = Some(ended);
                    // What it left running in its group would keep the output open.
                    end_group();
                }
                Ok(None) => {}
                Err(_) => break Some(Failure::new("command_failed", "the command could not be watched; nothing was typed")),
            }
        }
        if status.is_some() && !open {
            break None;
        }
        let now = Instant::now();
        if now >= deadline {
            let message = format!("the command did not finish within {} s; nothing was typed", timeout.as_secs_f64());
            break Some(Failure::new("timeout", message));
        }
        if !open {
            std::thread::sleep(POLL.min(deadline - now));
            continue;
        }
        let wait = POLL.min(deadline - now).as_millis() as i32;
        let mut ready = libc::pollfd { fd: stdout.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // Safety: one valid pollfd, for a descriptor this function owns.
        if unsafe { libc::poll(&mut ready, 1, wait) } <= 0 {
            continue;
        }
        match stdout.read(&mut buffer.0) {
            Ok(0) => open = false,
            // More than that is no password, and is not read.
            Ok(n) if output.0.len() + n > OUTPUT as usize => {
                break Some(Failure::new("command_failed", "the command printed too much; nothing was typed"));
            }
            Ok(n) => output.0.extend_from_slice(&buffer.0[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => open = false,
        }
    };
    if let Some(failure) = failure {
        end_group();
        let _ = child.wait();
        return Err(failure);
    }
    let status = status.expect("it ended");
    if !status.success() {
        let how = status.code().map_or_else(|| "was killed".to_string(), |code| format!("ended with exit status {code}"));
        return Err(Failure::new("command_failed", format!("the command {how}; nothing was typed")));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_command_printed_is_never_in_an_error() {
        let failure = |argv: &[&str], timeout: f64| run(argv[0], &argv[1..], Duration::from_secs_f64(timeout)).err().unwrap();
        let failed = failure(&["sh", "-c", "echo hunter2; echo hunter2 >&2; exit 3"], 5.0);
        assert_eq!(failed.code, "command_failed");
        assert!(!failed.message.contains("hunter2") && failed.message.contains("exit status 3"));
        assert_eq!(failure(&["sleep", "5"], 0.2).code, "timeout");
        assert_eq!(failure(&["no-such-program"], 1.0).code, "command_failed");
        assert_eq!(failure(&["sh", "-c", "head -c 70000 /dev/zero"], 5.0).message, "the command printed too much; nothing was typed");
        assert_eq!(run("printf", &["s3cret\\n"], Duration::from_secs(5)).unwrap().0, b"s3cret\n");
    }

    #[test]
    fn what_a_program_leaves_running_does_not_hold_it_up() {
        // A child in its group keeps the output open: it ends with the program.
        let started = Instant::now();
        let output = run("sh", &["-c", "sleep 30 & printf s3cret"], Duration::from_secs(10)).unwrap();
        assert_eq!((output.0.as_slice(), started.elapsed() < Duration::from_secs(3)), (&b"s3cret"[..], true));
        // One that left the group: the time is up for the output as for the program, and nothing here holds the output
        // any more: no reader is left behind.
        let dir = std::env::temp_dir().join(format!("ri3-agent-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        // It says its id once it is out of the group, and only then does the program end (else it would go with it).
        let script = format!(
            "setsid sh -c 'echo $$ >{0}; exec sleep 30' & while [ ! -s {0} ]; do sleep 0.01; done; printf s3cret",
            pid_file.display()
        );
        let started = Instant::now();
        let failure = run("sh", &["-c", &script], Duration::from_secs(1)).err().unwrap();
        assert_eq!((failure.code, started.elapsed() < Duration::from_secs(3)), ("timeout", true));
        let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
        let pipe = std::fs::read_link(format!("/proc/{pid}/fd/1")).unwrap();
        let ours = std::fs::read_dir("/proc/self/fd").unwrap().filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok());
        let held: Vec<_> = ours.filter(|target| *target == pipe).collect();
        // Safety: ending the test's own sleep.
        unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(pipe.to_string_lossy().starts_with("pipe:"), "{pipe:?}");
        assert!(held.is_empty(), "the output pipe is still open here");
        // A program that does not end goes with all it started.
        let started = Instant::now();
        let failure = run("sh", &["-c", "sleep 30 & sleep 30"], Duration::from_millis(300)).err().unwrap();
        assert_eq!((failure.code, started.elapsed() < Duration::from_secs(3)), ("timeout", true));
    }
}
