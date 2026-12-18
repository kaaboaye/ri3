//! What programs need to find this ri3: the environment of those it starts, and of those D-Bus and systemd start for
//! the user.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::backend::Backend;
use crate::state::Ri3;

/// Variables with the values they had, if any.
pub type SharedEnv = Vec<(String, Option<String>)>;

/// How long the user's D-Bus and systemd may take before ri3 goes on without their answer.
const PATIENCE: Duration = Duration::from_secs(3);

/// Runs a command to its end, but does not wait longer than `limit` for it: the desktop has to start, and to end, also
/// when D-Bus or systemd hang. A late command still does its work.
fn run_in_time(mut command: Command, limit: Duration) -> io::Result<Output> {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || done.send(command.stdin(Stdio::null()).output()));
    result.recv_timeout(limit).unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "it takes too long")))
}

/// What the user's systemd has for `names`. Another session of the same user, like i3 on the next VT, put it there
/// and shares it with ri3. Nothing if it does not say in time, so that nothing is put back later either.
fn shared_env(names: impl Iterator<Item = &'static str>) -> SharedEnv {
    let mut command = Command::new("systemctl");
    command.args(["--user", "show-environment"]);
    let output = run_in_time(command, PATIENCE);
    if output.as_ref().is_err_and(|err| err.kind() == io::ErrorKind::TimedOut) {
        tracing::warn!("systemctl --user does not answer, going on without it");
        return SharedEnv::new();
    }
    let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let value = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=')).map(str::to_string);
    names.map(|name| (name.to_string(), value(name))).collect()
}

/// Puts back what [`Ri3::export_session_env`] replaced, so services started after ri3 is gone find the session that
/// is still there.
pub fn restore_session_env(before: SharedEnv, wayland_display: &OsStr) {
    if before.is_empty() {
        return;
    }
    let run = |program: &str, args: &[&str], values: Vec<String>| {
        if !values.is_empty() {
            let mut command = Command::new(program);
            command.args(args).args(values);
            let result = run_in_time(command, PATIENCE);
            if !result.as_ref().is_ok_and(|o| o.status.success()) {
                tracing::warn!(?result, "could not restore the environment of the user's services");
            }
        }
    };
    let (set, unset): (SharedEnv, SharedEnv) = before.into_iter().partition(|(_, value)| value.is_some());
    let assignments = set.into_iter().map(|(name, value)| format!("{name}={}", value.unwrap_or_default())).collect();
    run("dbus-update-activation-environment", &["--systemd"], assignments);
    run("systemctl", &["--user", "unset-environment"], unset.into_iter().map(|(name, _)| name).collect());
    let bus_display = accessibility_bus_wayland_display();
    if should_stop_accessibility_bus_on_exit(bus_display.as_ref(), wayland_display) {
        stop_accessibility_bus();
    }
}

/// Extracts `name` from a NUL-separated `/proc/<pid>/environ` buffer.
fn environ_var(environ: &[u8], name: &[u8]) -> Option<OsString> {
    environ.split(|&b| b == 0).find_map(|entry| {
        let value = entry.strip_prefix(name)?.strip_prefix(b"=")?;
        Some(OsString::from_vec(value.to_vec()))
    })
}

/// Returns `Some(wayland_display)` if `at-spi-dbus-bus.service` is currently running (where the inner `Option` is
/// `None` if it has no `WAYLAND_DISPLAY`, e.g. from an X11 session), or `None` if the service is not running or its
/// environment could not be read.
fn accessibility_bus_wayland_display() -> Option<Option<OsString>> {
    let mut show = Command::new("systemctl");
    show.args(["--user", "show", "-p", "MainPID", "--value", "at-spi-dbus-bus.service"]);
    let output = run_in_time(show, PATIENCE).ok().filter(|o| o.status.success())?;
    let pid: u32 = String::from_utf8_lossy(&output.stdout).trim().parse().ok()?;
    if pid == 0 {
        return None;
    }
    let environ = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    Some(environ_var(&environ, b"WAYLAND_DISPLAY"))
}

/// On start, stop a running accessibility bus only if it does not belong to this Wayland session (e.g. left over
/// from an X11 session or an earlier Wayland display). Keeps a running bus across restarts and crash recoveries
/// under the same `WAYLAND_DISPLAY`.
fn should_stop_accessibility_bus_on_start(bus_display: Option<&Option<OsString>>, our_display: &OsStr) -> bool {
    bus_display.is_some_and(|display| display.as_deref() != Some(our_display))
}

/// On exit, stop the accessibility bus only if it belongs to this Wayland session, leaving any other session's bus
/// (such as a parallel i3 on another VT) untouched.
fn should_stop_accessibility_bus_on_exit(bus_display: Option<&Option<OsString>>, our_display: &OsStr) -> bool {
    bus_display.and_then(|display| display.as_deref()) == Some(our_display)
}

/// Stops `at-spi-dbus-bus.service` so D-Bus activation starts a fresh one with the current session's environment.
fn stop_accessibility_bus() {
    let mut stop = Command::new("systemctl");
    stop.args(["--user", "stop", "at-spi-dbus-bus.service"]);
    match run_in_time(stop, PATIENCE) {
        Ok(output) if output.status.success() => {}
        result => tracing::debug!(?result, "could not stop at-spi-dbus-bus.service"),
    }
}

/// Splits `command` into program and arguments when it uses no shell features (no pipes, redirections,
/// expansions, env assignments or builtins). Returns `None` when `/bin/sh -c` is needed.
pub fn simple_command(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => current.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' | '\\' | '!' => return None,
                        c => current.push(c),
                    }
                }
            }
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '$' | '`' | '\\' | '*' | '?' | '[' | ']' | '~' | '#' | '{'
            | '}' | '!' | '\n' | '\r' => return None,
            '=' if words.is_empty() => return None,
            c => {
                in_word = true;
                current.push(c);
            }
        }
    }
    if in_word {
        words.push(current);
    }
    let first = words.first()?;
    if first.is_empty() || is_shell_builtin(first) {
        return None;
    }
    Some(words)
}

fn is_shell_builtin(word: &str) -> bool {
    matches!(
        word,
        "." | ":"
            | "["
            | "alias"
            | "bg"
            | "break"
            | "builtin"
            | "case"
            | "cd"
            | "command"
            | "continue"
            | "declare"
            | "dirs"
            | "do"
            | "done"
            | "echo"
            | "elif"
            | "else"
            | "esac"
            | "eval"
            | "exec"
            | "exit"
            | "export"
            | "false"
            | "fc"
            | "fg"
            | "fi"
            | "for"
            | "function"
            | "getopts"
            | "hash"
            | "help"
            | "history"
            | "if"
            | "in"
            | "jobs"
            | "kill"
            | "let"
            | "local"
            | "popd"
            | "printf"
            | "pushd"
            | "pwd"
            | "read"
            | "readonly"
            | "return"
            | "set"
            | "shift"
            | "shopt"
            | "source"
            | "suspend"
            | "test"
            | "then"
            | "time"
            | "times"
            | "trap"
            | "true"
            | "type"
            | "typeset"
            | "ulimit"
            | "umask"
            | "unalias"
            | "unset"
            | "until"
            | "wait"
            | "while"
    )
}

impl Ri3 {
    /// `sh -c command` in the session environment.
    pub fn session_command(&self, command: &str) -> Command {
        let mut cmd = self.session_program(Path::new("/bin/sh"));
        cmd.arg("-c").arg(command);
        cmd
    }

    /// `program` in the session environment.
    pub fn session_program(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_remove("DISPLAY").env_remove("AT_SPI_BUS_ADDRESS").envs(self.session_env());
        if self.agent_name.is_some() {
            cmd.env_remove("NO_AT_BRIDGE");
        }
        if let Some(path) = &self.stand_ins_path {
            cmd.env("PATH", path);
        }
        cmd
    }

    /// What programs of this session need to find it: our Wayland socket, Xwayland's display, the IPC socket.
    fn session_env(&self) -> Vec<(&'static str, OsString)> {
        let mut env: Vec<(&'static str, OsString)> = vec![
            ("WAYLAND_DISPLAY", self.socket_name.clone()),
            ("XDG_SESSION_TYPE", "wayland".into()),
            ("XDG_CURRENT_DESKTOP", "ri3".into()),
            (ri3_ipc::SOCKET_ENV, self.ipc_socket.clone().into()),
            (ri3_ipc::RI3_SOCKET_ENV, self.ipc_socket.clone().into()),
        ];
        // Electron 28 to 37 only run on Wayland when told to; newer ones go by XDG_SESSION_TYPE.
        if std::env::var_os("ELECTRON_OZONE_PLATFORM_HINT").is_none() {
            env.push(("ELECTRON_OZONE_PLATFORM_HINT", "auto".into()));
        }
        if let Some(guide) = &self.guide {
            env.push((ri3_ipc::GUIDE_ENV, guide.clone().into()));
        }
        if let Some(display) = self.xwayland.display {
            env.push(("DISPLAY", format!(":{display}").into()));
        }
        if let Some(name) = &self.agent_name {
            // Chromium and Chrome run once per profile: with the user's profile they would open the page in the
            // user's running browser instead of here. Kept per session name, so logins survive.
            env.push(("CHROME_CONFIG_HOME", crate::agent::session_state_dir(name).join("config").into()));
            // Enable AT-SPI accessibility for toolkits inside agent sessions only (not the user's desktop, where
            // accessibility trees have a runtime cost).
            env.push(("ACCESSIBILITY_ENABLED", "1".into()));
            env.push(("GNOME_ACCESSIBILITY", "1".into()));
            env.push(("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1".into()));
            env.push(("QT_ACCESSIBILITY", "1".into()));
            env.push(("GTK_A11Y", "atspi".into()));
        }
        env
    }

    /// Gives the session environment to programs D-Bus starts on demand, like the portal behind Chromium's file
    /// chooser. Otherwise they open their windows wherever D-Bus itself was started, for an agent session in the
    /// user's ri3. Only for a bus that belongs to this session: an agent's private one, or the user's on real
    /// hardware (where systemd's user services get it too).
    ///
    /// Remembers what the user's services had before, for [`restore_session_env`].
    pub fn export_session_env(&mut self) {
        let systemd = matches!(self.backend, Backend::Udev(_));
        let is_supervised_agent = self.agent.supervisor.is_some();
        if !systemd && !is_supervised_agent {
            return;
        }
        // After a restart that is already known: the services have what the previous ri3 gave them.
        if systemd && self.env_before.is_empty() {
            let names = self.session_env().into_iter().map(|(name, _)| name).chain(["AT_SPI_BUS_ADDRESS"]);
            self.env_before = shared_env(names);
        }
        let mut cmd = Command::new("dbus-update-activation-environment");
        cmd.args(systemd.then_some("--systemd"));
        for (name, value) in self.session_env() {
            let mut assignment = OsString::from(format!("{name}="));
            assignment.push(value);
            cmd.arg(assignment);
        }
        let wayland_display = self.socket_name.clone();
        let update = move || {
            match run_in_time(cmd, PATIENCE) {
                Ok(output) if output.status.success() => {}
                result => tracing::warn!(?result, "could not update D-Bus's environment; portals may not work"),
            }
            if systemd {
                let mut unset = Command::new("systemctl");
                unset.args(["--user", "unset-environment", "AT_SPI_BUS_ADDRESS"]);
                let _ = run_in_time(unset, PATIENCE);
                let bus_display = accessibility_bus_wayland_display();
                if should_stop_accessibility_bus_on_start(bus_display.as_ref(), &wayland_display) {
                    stop_accessibility_bus();
                }
            }
            if is_supervised_agent {
                crate::agent::services::enable_accessibility();
            }
        };
        if self.handover.is_some() {
            // Hardly anything is new after a restart, so nobody has to wait for it.
            drop(std::thread::spawn(update));
        } else {
            update();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_that_hang_are_not_waited_for() {
        let mut quick = Command::new("echo");
        quick.arg("answer");
        assert_eq!(run_in_time(quick, Duration::from_secs(20)).unwrap().stdout, b"answer\n");
        let mut hangs = Command::new("sleep");
        hangs.arg("5");
        let before = std::time::Instant::now();
        assert_eq!(run_in_time(hangs, Duration::from_millis(50)).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(before.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn simple_commands_skip_the_shell() {
        assert_eq!(
            simple_command("foot -e /tmp/text"),
            Some(vec!["foot".into(), "-e".into(), "/tmp/text".into()])
        );
        assert_eq!(
            simple_command("  xfce4-terminal\t--command   /tmp/text  "),
            Some(vec!["xfce4-terminal".into(), "--command".into(), "/tmp/text".into()])
        );
        assert_eq!(
            simple_command("chromium --user-data-dir=/tmp/c --app=file:///tmp/page.html"),
            Some(vec![
                "chromium".into(),
                "--user-data-dir=/tmp/c".into(),
                "--app=file:///tmp/page.html".into(),
            ])
        );
        assert_eq!(
            simple_command(r#"foot -T "My Terminal" -e '/path/with spaces/run' ''"#),
            Some(vec!["foot".into(), "-T".into(), "My Terminal".into(), "-e".into(), "/path/with spaces/run".into(), String::new()])
        );
    }

    #[test]
    fn shell_features_still_use_the_shell() {
        for command in [
            "",
            "   ",
            "FOO=bar foot",
            "foot | cat",
            "foot &",
            "foot; echo done",
            "foot > /dev/null",
            "foot $HOME",
            r#"foot "$HOME""#,
            "foot `which sh`",
            "foot *.txt",
            "foot ~/file",
            "foot --dir=~/file",
            "foot # comment",
            "foot \\n",
            r#"foot "unclosed"#,
            "foot 'unclosed",
            "foot\nbar",
            "cd /tmp",
            "exec foot",
            "true",
            "export A=1",
            "'' arg",
        ] {
            assert_eq!(simple_command(command), None, "expected shell for {command:?}");
        }
    }

    #[test]
    fn direct_spawn_respects_overridden_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("ri3-env-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ri3-direct-path-probe");
        std::fs::write(&script, "#!/bin/sh\necho from-custom-path\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let output = Command::new("ri3-direct-path-probe").env("PATH", &dir).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(output.status.success());
        assert_eq!(output.stdout, b"from-custom-path\n");
    }

    #[test]
    fn environ_var_parses_nul_separated_entries() {
        let env = b"DISPLAY=:0\0WAYLAND_DISPLAY=wayland-1\0WAYLAND_DISPLAY_EXTRA=ignored\0";
        assert_eq!(environ_var(env, b"WAYLAND_DISPLAY"), Some(OsString::from("wayland-1")));
        assert_eq!(environ_var(env, b"DISPLAY"), Some(OsString::from(":0")));
        assert_eq!(environ_var(env, b"MISSING"), None);
        assert_eq!(environ_var(b"WAYLAND_DISPLAY_EXTRA=foo\0", b"WAYLAND_DISPLAY"), None);
    }

    #[test]
    fn accessibility_bus_stop_decisions_match_session_owner() {
        let ours = OsStr::new("wayland-1");
        let same = Some(OsString::from("wayland-1"));
        let other = Some(OsString::from("wayland-0"));
        let x11: Option<OsString> = None;

        // Startup: stop stale X11 or other Wayland session's bus, keep our own or absent bus.
        assert!(!should_stop_accessibility_bus_on_start(None, ours));
        assert!(should_stop_accessibility_bus_on_start(Some(&x11), ours));
        assert!(should_stop_accessibility_bus_on_start(Some(&other), ours));
        assert!(!should_stop_accessibility_bus_on_start(Some(&same), ours));

        // Exit: stop only our own bus, leave X11 / other Wayland session's bus alone.
        assert!(!should_stop_accessibility_bus_on_exit(None, ours));
        assert!(!should_stop_accessibility_bus_on_exit(Some(&x11), ours));
        assert!(!should_stop_accessibility_bus_on_exit(Some(&other), ours));
        assert!(should_stop_accessibility_bus_on_exit(Some(&same), ours));
    }
}
