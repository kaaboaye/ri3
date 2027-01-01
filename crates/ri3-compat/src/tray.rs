//! Tray programs that need help to show their icon. The bar has the D-Bus tray (StatusNotifierItem) only, not X11's.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode};

/// nm-applet uses the D-Bus tray only when told to. Where the bar has network controls of its own it is not needed and not
/// started, unless it is asked for with `--indicator`, which i3 configs do not have.
pub fn nm_applet(args: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = args.collect();
    let asked_for = args.iter().any(|a| a == "--indicator");
    if !asked_for && bar_has_controls() {
        eprintln!("nm-applet was not started: the bar has network controls (start it with --indicator to have both)");
        return ExitCode::SUCCESS;
    }
    let Some(program) = crate::find_real("nm-applet") else { return not_installed("nm-applet") };
    let mut command = Command::new(program);
    command.arg("--indicator").args(args.iter().filter(|a| *a != "--indicator"));
    crate::exec(command)
}

/// Whether a bar of this ri3 has ri3's controls (`system_controls`).
fn bar_has_controls() -> bool {
    let ask = |id: &str| {
        let output = Command::new("ri3-msg").args(["-t", "get_bar_config", id]).output().ok()?;
        String::from_utf8(output.stdout).ok()
    };
    // The reply without an id is a list of them: ["bar-0","top"].
    let ids = ask("").unwrap_or_default();
    ids.split('"').skip(1).step_by(2).any(|id| ask(id).is_some_and(|config| config.contains("\"ri3_controls\":true")))
}

/// pasystray knows the D-Bus tray only when built with libappindicator. Otherwise it crashes on Wayland, and on X11 it
/// would run without an icon, so it is not started at all.
pub fn pasystray(args: impl Iterator<Item = OsString>) -> ExitCode {
    let Some(program) = crate::find_real("pasystray") else { return not_installed("pasystray") };
    if !uses_appindicator(&program) {
        eprintln!("pasystray was not started: it was built without libappindicator, so it only knows the X11 tray");
        return ExitCode::SUCCESS;
    }
    let mut command = Command::new(program);
    command.args(args);
    crate::exec(command)
}

fn not_installed(name: &str) -> ExitCode {
    eprintln!("{name}: not installed");
    ExitCode::from(127)
}

/// Whether the program is linked to libappindicator or libayatana-appindicator: their names are in the file.
fn uses_appindicator(program: &Path) -> bool {
    let name = b"appindicator";
    std::fs::read(program).is_ok_and(|bytes| bytes.windows(name.len()).any(|w| w == name))
}
