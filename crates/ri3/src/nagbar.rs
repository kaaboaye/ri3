//! Errors on the screen, shown with `ri3-nagbar` like i3 does with i3-nagbar: a config with errors (at startup and
//! after a reload, with a button that opens it in an editor) and key bindings whose command makes no sense.

use std::process::Child;

use ri3_ipc::reply::CommandResult;

use crate::bars::shell_quote;
use crate::state::Ri3;

#[derive(Default)]
pub struct Nagbars {
    config: Option<Child>,
    command: Option<Child>,
    notice: Option<Child>,
}

/// `-b LABEL ACTION`: a button that runs a shell command in a terminal.
type Button = (&'static str, String);

impl Ri3 {
    /// Shows that the config has errors, if it has.
    pub fn show_config_errors(&mut self) {
        let Some(file) = self.config.error_file.clone() else { return };
        let mut buttons = vec![("edit config", format!("i3-sensible-editor {} && i3-msg reload", shell_quote(&file)))];
        buttons.extend(self.show_errors_button("config-errors", &self.config.errors));
        if !is_running(&mut self.nagbars.config) {
            self.nagbars.config = self.start_nagbar("You have an error in your i3 config file!", &buttons);
        }
    }

    /// Shows what ri3-session has to say about this start, such as that ri3 crashed.
    pub fn show_notice(&mut self) {
        if let Some(notice) = self.keeper.as_ref().and_then(|k| k.notice.clone()) {
            self.show_message(&notice);
        }
    }

    pub fn show_message(&mut self, message: &str) {
        if !is_running(&mut self.nagbars.notice) {
            self.nagbars.notice = self.start_nagbar(message, &[]);
        }
    }

    /// Shows that a key binding runs something that is not a command.
    pub fn show_command_error(&mut self, command: &str, result: &CommandResult) {
        let parts = [Some(command), result.error.as_deref(), result.input.as_deref(), result.errorposition.as_deref()];
        let lines: Vec<String> = parts.into_iter().flatten().map(str::to_string).collect();
        tracing::error!("{}", lines.join("\n"));
        let button = self.show_errors_button("command-errors", &lines);
        if !is_running(&mut self.nagbars.command) {
            let message = "The configured command for this shortcut could not be run successfully.";
            self.nagbars.command = self.start_nagbar(message, button.as_slice());
        }
    }

    /// Takes the messages off the screen: before a reload, or when ri3 exits.
    pub fn stop_nagbars(&mut self) {
        for mut child in [self.nagbars.config.take(), self.nagbars.command.take(), self.nagbars.notice.take()].into_iter().flatten() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Writes `lines` to a file and returns the button that shows it.
    fn show_errors_button(&self, name: &str, lines: &[String]) -> Option<Button> {
        let path = ri3_ipc::runtime_dir().join(format!("{name}-{}", self.socket_name.display()));
        match std::fs::write(&path, lines.join("\n") + "\n") {
            Ok(()) => Some(("show errors", format!("i3-sensible-pager {}", shell_quote(&path.display().to_string())))),
            Err(err) => {
                tracing::warn!(?err, path = %path.display(), "cannot write down the errors");
                None
            }
        }
    }

    fn start_nagbar(&self, message: &str, buttons: &[Button]) -> Option<Child> {
        let Some(program) = crate::stand_ins::find_program("ri3-nagbar") else {
            tracing::warn!("ri3-nagbar is not installed, so errors are only in this log");
            return None;
        };
        let mut cmd = self.session_program(&program);
        cmd.args(["-t", "error", "-m", message]);
        if let Some(font) = &self.config.config.font {
            cmd.args(["-f", font]);
        }
        for (label, action) in buttons {
            cmd.args(["-b", label, action]);
        }
        match cmd.spawn() {
            Ok(child) => Some(child),
            Err(err) => {
                tracing::warn!(?err, "cannot start ri3-nagbar");
                None
            }
        }
    }
}

fn is_running(child: &mut Option<Child>) -> bool {
    child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
}
