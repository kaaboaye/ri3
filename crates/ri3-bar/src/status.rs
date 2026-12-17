//! The `status_command` process: its stdout feeds the status line, its stdin gets click events.

use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};

use rustix::process::Signal;

use crate::protocol::{Block, Click, ClickWriter, StatusParser, Update};

pub struct Status {
    child: Child,
    stdin: Option<ChildStdin>,
    parser: StatusParser,
    clicks: ClickWriter,
}

impl Status {
    /// Starts `command` through `sh -c`, like i3bar. The child shares the bar's process group, so stopping the
    /// bar's group stops it too, and it gets SIGTERM if the bar dies.
    pub fn spawn(command: &str) -> io::Result<(Status, ChildStdout)> {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(command).stdin(Stdio::piped()).stdout(Stdio::piped());
        // Safety: only calls prctl, which is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| Ok(rustix::process::set_parent_process_death_signal(Some(Signal::TERM))?));
        }
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stdin = child.stdin.take();
        Ok((Status { child, stdin, parser: StatusParser::default(), clicks: ClickWriter::default() }, stdout))
    }

    /// Reads what the command printed (one read, the event loop calls again while there is more). Returns the
    /// updates, or `None` at end of file.
    pub fn read(&mut self, stdout: &mut ChildStdout) -> Option<Vec<Update>> {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => return None,
                Ok(n) => return Some(self.parser.push(&buf[..n])),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
    }

    pub fn wants_clicks(&self) -> bool {
        self.parser.wants_clicks()
    }

    /// Sends a click event, if the command asked for them.
    pub fn click(&mut self, click: &Click) {
        if !self.wants_clicks() {
            return;
        }
        let bytes = self.clicks.encode(click);
        if let Some(stdin) = &mut self.stdin
            && stdin.write_all(&bytes).and_then(|()| stdin.flush()).is_err()
        {
            self.stdin = None;
        }
    }

    pub fn try_wait(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// i3bar's error status line: a red `Error: ` and the message.
pub fn error_blocks(message: &str) -> Vec<Block> {
    ["Error: ", message]
        .into_iter()
        .zip(["error", "error_message"])
        .map(|(text, name)| Block {
            name: Some(name.into()),
            color: Some("#ff0000".into()),
            separator: false,
            separator_block_width: Some(0),
            ..Block::text(text)
        })
        .collect()
}

/// The message i3bar shows when the status command exits.
pub fn exit_message(status: Option<ExitStatus>) -> String {
    match status.and_then(|s| s.code()) {
        Some(126) => "status_command is not executable (exit 126)".into(),
        Some(127) => "status_command not found or is missing a library dependency (exit 127)".into(),
        Some(code) => format!("status_command process exited unexpectedly (exit {code})"),
        None => "status_command process exited unexpectedly".into(),
    }
}
