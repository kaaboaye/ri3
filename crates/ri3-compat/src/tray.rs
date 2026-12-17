//! Tray programs that need help to show their icon. The bar has the D-Bus tray (StatusNotifierItem) only, not X11's.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode};

/// nm-applet uses the D-Bus tray only when told to.
pub fn nm_applet(args: impl Iterator<Item = OsString>) -> ExitCode {
    let Some(program) = crate::find_real("nm-applet") else { return not_installed("nm-applet") };
    let mut command = Command::new(program);
    command.arg("--indicator").args(args.filter(|a| a != "--indicator"));
    crate::exec(command)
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
