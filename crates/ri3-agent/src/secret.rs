//! Typing a secret (`type` with `from_command`): what a program prints is typed without the agent ever seeing it. The
//! program runs here, with the agent's environment and without a shell, so it can ask the user, e.g. for approval in
//! the 1Password app.
//!
//! - It goes only where the agent said: a page of `expect_domain`/`expect_url` in a browser (see [`crate::domain`]), or
//!   the window `expect_window` names outside one. That is checked before the program runs (so a password manager does
//!   not even ask for a wrong page), again before the first character, and after every character.
//! - One character at a time. ri3 types each only into the window and focus (surface, text field) the check before it
//!   saw (`focus_serial`); in a browser the next goes out only once the field has one character more, and still has the
//!   focus in a page of the expected domain. A page that moves the focus elsewhere gets at most the character on its
//!   way, as AT-SPI tells of a change only after the page made it.
//! - Errors say what failed with fixed words: no address, title, field name or text of the page, which could quote what
//!   was typed. The output itself is never returned, logged or kept; it is wiped from memory here.
//! - The window keeps a mark in ri3 from the first character on (see `a11y::Guard`): no screenshots, and no text of its
//!   page from `elements`, until the page is gone or the agent unlocks them.

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::a11y::{SecretVerifier, verify_non_browser_window_a11y};
use crate::actions::typed_out;
use crate::domain::{TargetKind, TargetPolicy, WindowRule};
use crate::session::{Failure, Reply, to_session};

/// How long the program may take (the user may have to approve), and how much it may print.
const TIME: f64 = 120.0;
const OUTPUT: u64 = 64 * 1024;
const POLL: Duration = Duration::from_millis(50);
/// How long a character may take to show up in the field, and how often to look.
const ARRIVAL: Duration = Duration::from_secs(1);
const ARRIVAL_POLL: Duration = Duration::from_millis(4);

/// The message for a failure in the secret's path: fixed words by code, never what a page or window said.
fn message(code: &str, partial: bool) -> &'static str {
    if partial {
        return match code {
            "user_in_control" => "the user took control while typing; only part of it was typed and the rest of the batch was not run",
            "focus_changed" => "the focus changed while typing; only part of it was typed and the rest of the batch was not run",
            "window_gone" => "the window went away while typing; only part of it was typed and the rest of the batch was not run",
            "not_responding" => "the app stopped taking input while typing; only part of it was typed and the rest of the batch was not run",
            _ => "the page or the field changed while typing; only part of it was typed and the rest of the batch was not run",
        };
    }
    match code {
        "user_in_control" => "the user is in control of the session; nothing was typed",
        "focus_changed" => "the focused window is not the expected one, or the focus changed; nothing was typed",
        "domain_mismatch" => "the focused field is not in a page of the expected domain or URL; nothing was typed",
        "not_editable" => "the focused element is not an editable field; nothing was typed",
        "not_password_field" => "the focused element is not a password field; nothing was typed",
        "not_focused" => "no element of the focused window has the focus; nothing was typed",
        "ambiguous_window" => "the focused window cannot be told apart from another one; nothing was typed",
        "x11_unsupported" => "secrets are not typed into X11 windows (their titles cannot be hidden); nothing was typed",
        "a11y_unavailable" => "the accessibility tree needed to check the field is not available; nothing was typed",
        "timeout" => "checking the field took too long; nothing was typed",
        "invalid_params" => "the target does not fit the focused window; nothing was typed",
        "secret_protected" => "nothing was typed",
        "window_gone" => "the window went away before it took the first character; nothing more was typed",
        "not_responding" => "the app did not take the first character; nothing more was typed",
        _ => "the field could not be checked; nothing was typed",
    }
}

/// A failure before anything was typed, with a fixed message.
fn refused(err: &Failure) -> Reply {
    let code = match err.code {
        "user_in_control" | "focus_changed" | "domain_mismatch" | "not_editable" | "not_password_field" | "not_focused"
        | "ambiguous_window" | "a11y_unavailable" | "timeout" | "invalid_params" | "no_session" | "no_ri3"
        | "x11_unsupported" => err.code,
        _ => "failed",
    };
    Ok(Failure::new(code, message(code, false)).reply())
}

/// A failure after `typed` characters went out.
fn stopped(code: &'static str, typed: usize) -> Reply {
    if typed == 0 {
        return Ok(Failure::new(code, message(code, false)).reply());
    }
    let code = match code {
        "user_in_control" | "focus_changed" | "window_gone" | "not_responding" => code,
        _ => "domain_changed",
    };
    let mut reply = Failure::new(code, message(code, true)).reply();
    reply["typed"] = json!(typed);
    Ok(reply)
}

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

/// Characters that are wiped when they are no longer needed.
struct SecretChars(Vec<char>);

impl Drop for SecretChars {
    fn drop(&mut self) {
        self.0.fill('\0');
    }
}

pub fn type_output(session: &str, params: &Value) -> Reply {
    if params.get("text").is_some() {
        return Err("type takes text or from_command, not both".into());
    }
    let policy = TargetPolicy::from_params_required(params)?;
    let command: Option<Vec<&str>> = params["from_command"].as_array().and_then(|a| a.iter().map(Value::as_str).collect());
    let Some((program, arguments)) = command.as_deref().and_then(<[&str]>::split_first) else {
        return Err("from_command is a program and its arguments: [\"op\", \"read\", \"op://…\"]".into());
    };
    let status = to_session(session, json!({ "action": "status", "own_titles": true }))?;
    if status["success"] != true {
        return Ok(status);
    }
    if status["user_in_control"] == true {
        return failed("user_in_control", "the user is in control of the session");
    }
    let Some(window) = status["focused"]["id"].as_u64() else {
        return failed("focus_changed", "no window has the focus");
    };
    // Xwayland keeps an X11 window's title (`_NET_WM_NAME`) for every X11 tool to read (`wmctrl -l`), where a page or
    // program could put what was typed; ri3 cannot hide it there as it does in its own lists.
    if status["focused"]["x11"] == true {
        return refused(&Failure::new("x11_unsupported", ""));
    }

    // Before the program runs, so that a password manager does not even ask for a wrong page.
    let checked = match &policy.kind {
        TargetKind::Browser(_) => SecretVerifier::open(session, window).and_then(|(_, doc)| policy.verify_browser(&doc)),
        TargetKind::Window(rule) => verify_window(&status, window, rule)
            .and_then(|_| verify_non_browser_window_a11y(session, window, policy.expect_password)),
    };
    if let Err(err) = checked {
        return refused(&err);
    }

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
    // Return or Tab inside would send a form, or run a line in a terminal, with only part of it.
    if text.chars().any(char::is_control) {
        return failed("command_failed", "its output has a line end, tab or other control character inside");
    }
    // As many as bytes at most, so that the vector is never moved, leaving a copy behind.
    let mut chars = SecretChars(Vec::with_capacity(text.len()));
    chars.0.extend(text.chars());
    match &policy.kind {
        TargetKind::Browser(_) => type_into_page(session, window, &policy, &chars.0),
        TargetKind::Window(rule) => type_into_window(session, window, rule, policy.expect_password, &chars.0),
    }
}

/// Checks the focused window against `expect_window`: still `expected_window`, with its app id and title.
fn verify_window(status: &Value, expected_window: u64, rule: &WindowRule) -> Result<Option<u64>, Failure> {
    if status["success"] != true {
        return Err(Failure::new("failed", "session status check failed"));
    }
    if status["user_in_control"] == true {
        return Err(Failure::new("user_in_control", "the user is in control of the session"));
    }
    if status["focused"]["id"].as_u64() != Some(expected_window) {
        return Err(Failure::new("focus_changed", "another window has the focus now"));
    }
    rule.verify_window(status["focused"]["app_id"].as_str(), status["focused"]["title"].as_str())?;
    Ok(status["focus_serial"].as_u64())
}

/// Sends one character, only into `window` with the focus as at `focus_serial`, and waits until ri3 typed it and the app
/// took it (`wait`: ri3 answers then, at the pace of the app). A failure says why, and whether the character may have
/// gone out.
fn send(session: &str, ch: char, window: u64, focus_serial: Option<u64>, page: &Value) -> Result<(), (&'static str, bool)> {
    let mut piece = String::with_capacity(4);
    piece.push(ch);
    let request = json!({ "action": "type", "text": piece, "secret": true, "window": window, "focus_serial": focus_serial,
                          "page": page, "wait": true });
    // Safety: zeroing bytes of an owned String right before dropping.
    unsafe { piece.as_bytes_mut().fill(0) };
    let reply = to_session(session, request).map_err(|err| (err.code, false))?;
    if reply["success"] != true {
        return Err(match reply["code"].as_str() {
            Some("user_in_control") => ("user_in_control", false),
            // It went out, and the app did not take it.
            Some("window_gone") => ("window_gone", true),
            Some("not_responding") => ("not_responding", true),
            _ => ("focus_changed", false),
        });
    }
    if reply["paced"] == true {
        return Ok(());
    }
    typed_out(session).map_err(|err| (if err.code == "focus_changed" { "focus_changed" } else { "domain_changed" }, true))
}

/// Types into the focused field of a page, one character at a time, each once the one before arrived in the field and
/// the field still has the focus in a page the policy allows.
fn type_into_page(session: &str, window: u64, policy: &TargetPolicy, chars: &[char]) -> Reply {
    // Again, as the page may have changed while the program ran.
    let (mut verifier, doc) = match SecretVerifier::open(session, window) {
        Ok(v) => v,
        Err(err) => return refused(&err),
    };
    if let Err(err) = policy.verify_browser(&doc) {
        return refused(&err);
    }
    let (Some(base), Some(mut focus_serial)) = (verifier.char_count(), doc.focus_serial) else {
        return refused(&Failure::new("a11y_unavailable", ""));
    };
    let element = doc.element_id.clone();
    let page = json!({ "doc": doc.top_document_id, "element": element, "holder": doc.top_document_holder });
    for (typed, &ch) in chars.iter().enumerate() {
        if let Err((code, out)) = send(session, ch, window, Some(focus_serial), &page) {
            return stopped(code, typed + usize::from(out));
        }
        let expected = base + typed as i32 + 1;
        match arrived(session, &mut verifier, policy, &element, expected) {
            Ok(serial) => focus_serial = serial,
            Err(code) => return stopped(code, typed + 1),
        }
    }
    Ok(json!({ "success": true }))
}

/// Waits until the field has `expected` characters, while it keeps the focus in a page the policy allows. Returns the
/// `focus_serial` that check saw, for the next character.
fn arrived(
    session: &str,
    verifier: &mut SecretVerifier,
    policy: &TargetPolicy,
    element: &str,
    expected: i32,
) -> Result<u64, &'static str> {
    let started = Instant::now();
    loop {
        let doc = verifier.reverify(session).map_err(|err| match err.code {
            "user_in_control" | "focus_changed" => err.code,
            _ => "domain_changed",
        })?;
        if doc.element_id != element || policy.verify_browser(&doc).is_err() {
            return Err("domain_changed");
        }
        let count = verifier.char_count().ok_or("domain_changed")?;
        match (count.cmp(&expected), doc.focus_serial) {
            (std::cmp::Ordering::Equal, Some(serial)) => return Ok(serial),
            (std::cmp::Ordering::Less, _) if started.elapsed() < ARRIVAL => std::thread::sleep(ARRIVAL_POLL),
            _ => return Err("domain_changed"),
        }
    }
}

/// Types into a window outside a browser (`expect_window`), one character at a time, each only while the window is
/// still the focused one with the expected app id and title (and a password field focused, if asked for).
fn type_into_window(session: &str, window: u64, rule: &WindowRule, expect_password: bool, chars: &[char]) -> Reply {
    for (typed, &ch) in chars.iter().enumerate() {
        let status = to_session(session, json!({ "action": "status", "own_titles": true }))?;
        let focus_serial = match verify_window(&status, window, rule) {
            Ok(serial) => serial,
            Err(err) if typed == 0 => return refused(&err),
            Err(err) => return stopped(if err.code == "user_in_control" { err.code } else { "focus_changed" }, typed),
        };
        if expect_password && let Err(err) = verify_non_browser_window_a11y(session, window, true) {
            return if typed == 0 { refused(&err) } else { stopped("focus_changed", typed) };
        }
        if let Err((code, out)) = send(session, ch, window, focus_serial, &Value::Null) {
            return stopped(code, typed + usize::from(out));
        }
    }
    let status = to_session(session, json!({ "action": "status", "own_titles": true }))?;
    if let Err(err) = verify_window(&status, window, rule) {
        return stopped(if err.code == "user_in_control" { err.code } else { "focus_changed" }, chars.len());
    }
    Ok(json!({ "success": true }))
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

    #[test]
    fn failures_in_the_secret_path_have_fixed_words() {
        let canary = "SECRET_LEAK_CANARY";
        for code in ["domain_mismatch", "not_focused", "ambiguous_window", "x11_unsupported", "a11y_unavailable", "whatever"] {
            let err = Failure::new(code, format!("url https://{canary}.evil/path, field {canary}, title {canary}"));
            let reply = refused(&err).unwrap();
            assert!(!reply.to_string().contains(canary), "{reply}");
            assert!(reply["error"].as_str().unwrap().ends_with("nothing was typed"), "{reply}");
            assert_eq!(reply["code"], if code == "whatever" { "failed" } else { code });
        }
        let partial = stopped("not_focused", 3).unwrap();
        assert_eq!((partial["code"].as_str(), partial["typed"].as_u64()), (Some("domain_changed"), Some(3)));
        let none = stopped("focus_changed", 0).unwrap();
        assert_eq!((none["code"].as_str(), none.get("typed")), (Some("focus_changed"), None));
    }
}
