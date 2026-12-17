//! `type` with `from_command`: types what a program prints, such as a password from `op read`, without the agent ever
//! seeing it. The program runs here, with the agent's environment and without a shell, so it can ask the user, e.g. for
//! approval in the 1Password app.
//!
//! The output is never returned, logged or kept: errors only say that something failed, not what the program printed or
//! said. It is typed into the window that had the focus when the agent asked, and only while that window keeps it.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::actions::type_text;
use crate::session::{Failure, Reply, to_session};

/// How long the program may take (the user may have to approve), and how much it may print.
const TIME: f64 = 120.0;
const OUTPUT: u64 = 64 * 1024;
const POLL: Duration = Duration::from_millis(50);

fn failed(code: &'static str, message: &str) -> Reply {
    Ok(Failure::new(code, format!("{message}; nothing was typed")).reply())
}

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
        return failed("user_in_control", "the user is in control of the session");
    }
    // Sessions from before ri3 could say which window has the focus could not keep the text from another one.
    let Some(window) = status["focused"]["id"].as_u64() else {
        return failed("focus_changed", "no window has the focus");
    };
    let timeout = Duration::from_secs_f64(params["timeout"].as_f64().unwrap_or(TIME).clamp(0.0, 3600.0));
    let output = match run(program, arguments, timeout) {
        Ok(output) => output,
        Err(failure) => return Ok(failure.reply()),
    };
    let Ok(text) = std::str::from_utf8(&output.0) else { return failed("command_failed", "its output is not text") };
    // `op read` and the like end with a line end, which would press Return.
    let text = text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(text);
    if text.is_empty() {
        return failed("command_failed", "it printed nothing");
    }
    let reply = type_text(session, text, Some(window))?;
    if reply["success"] == true {
        return Ok(json!({ "success": true }));
    }
    // ri3's reasons may quote the text, as for a character that cannot be typed.
    let code = reply["code"].as_str().map_or("failed", |code| match code {
        "focus_changed" => "focus_changed",
        "user_in_control" => "user_in_control",
        _ => "failed",
    });
    let typed = if reply.get("typed").is_some() { "only part of it was typed" } else { "nothing was typed" };
    Ok(Failure::new(code, format!("the output could not be typed ({code}); {typed}")).reply())
}

/// Runs the program and returns what it printed. Its own errors are not passed on: they may quote what it read.
fn run(program: &str, arguments: &[&str], timeout: Duration) -> Result<Secret, Failure> {
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| Failure::new("command_failed", format!("cannot start {program}: {}; nothing was typed", err.kind())))?;
    let mut stdout = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut output = Secret(Vec::new());
        // More than that is no password, and is not read.
        let _ = (&mut stdout).take(OUTPUT + 1).read_to_end(&mut output.0);
        output
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => std::thread::sleep(POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let message = format!("the command did not finish within {} s; nothing was typed", timeout.as_secs());
                return Err(Failure::new("timeout", message));
            }
        }
    };
    // What it left running may hold the output open; it is not waited for.
    let output = reader.join().unwrap_or(Secret(Vec::new()));
    // It may have been killed by not being read any further.
    if output.0.len() as u64 > OUTPUT {
        return Err(Failure::new("command_failed", "the command printed too much; nothing was typed"));
    }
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
}
