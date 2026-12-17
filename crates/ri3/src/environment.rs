//! What programs need to find this ri3: the environment of those it starts, and of those D-Bus and systemd start for
//! the user.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use crate::backend::Backend;
use crate::state::Ri3;

/// Variables with the values they had, if any.
pub type SharedEnv = Vec<(String, Option<String>)>;

/// What the user's systemd has for `names`. Another session of the same user, like i3 on the next VT, put it there
/// and shares it with ri3.
fn shared_env(names: impl Iterator<Item = &'static str>) -> SharedEnv {
    let output = Command::new("systemctl").args(["--user", "show-environment"]).output();
    let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let value = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=')).map(str::to_string);
    names.map(|name| (name.to_string(), value(name))).collect()
}

/// Puts back what [`Ri3::export_session_env`] replaced, so services started after ri3 is gone find the session that
/// is still there.
pub fn restore_session_env(before: SharedEnv) {
    let run = |program: &str, args: &[&str], values: Vec<String>| {
        if !values.is_empty() {
            let result = Command::new(program).args(args).args(values).status();
            if !result.as_ref().is_ok_and(|s| s.success()) {
                tracing::warn!(?result, "could not restore the environment of the user's services");
            }
        }
    };
    let (set, unset): (SharedEnv, SharedEnv) = before.into_iter().partition(|(_, value)| value.is_some());
    let assignments = set.into_iter().map(|(name, value)| format!("{name}={}", value.unwrap_or_default())).collect();
    run("dbus-update-activation-environment", &["--systemd"], assignments);
    run("systemctl", &["--user", "unset-environment"], unset.into_iter().map(|(name, _)| name).collect());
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
        cmd.env_remove("DISPLAY").envs(self.session_env());
        if let Some(dir) = &self.stand_ins {
            cmd.env("PATH", crate::stand_ins::search_path(dir));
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
        if !systemd && std::env::var_os(crate::agent::PRIVATE_BUS_ENV).is_none() {
            return;
        }
        // After a restart that is already known: the services have what the previous ri3 gave them.
        if systemd && self.env_before.is_empty() {
            self.env_before = shared_env(self.session_env().into_iter().map(|(name, _)| name));
        }
        let mut cmd = Command::new("dbus-update-activation-environment");
        cmd.args(systemd.then_some("--systemd"));
        for (name, value) in self.session_env() {
            let mut assignment = OsString::from(format!("{name}="));
            assignment.push(value);
            cmd.arg(assignment);
        }
        let mut update = move || match cmd.status() {
            Ok(status) if status.success() => {}
            result => tracing::warn!(?result, "could not update D-Bus's environment; portals may not work"),
        };
        if self.handover.is_some() {
            // Hardly anything is new after a restart, so nobody has to wait for it.
            drop(std::thread::spawn(update));
        } else {
            update();
        }
    }
}
