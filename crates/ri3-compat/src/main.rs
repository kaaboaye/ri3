//! Stand-ins for programs i3 configs and scripts start, so they work on ri3 as they are: `i3-sensible-terminal`,
//! `i3-sensible-editor`, `i3-sensible-pager`, `i3lock`, `nm-applet` and `pasystray`. Which one it is comes from the name it is started by;
//! ri3 puts links with these names on the `PATH` of everything it starts (see `ri3/src/stand_ins.rs`).
//!
//! The first three do what i3's shell scripts do, which may not be installed: they run the first program of a list
//! that exists.

mod i3lock;
mod tray;

use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Terminals in the order of i3-sensible-terminal, but first the ones that run on Wayland.
const TERMINALS: [&str; 32] = [
    "x-terminal-emulator",
    "mate-terminal",
    "gnome-terminal",
    "terminator",
    "xfce4-terminal",
    "roxterm",
    "termite",
    "terminology",
    "qterminal",
    "tilix",
    "konsole",
    "kitty",
    "guake",
    "tilda",
    "alacritty",
    "hyper",
    "wezterm",
    "rio",
    "foot",
    "ghostty",
    "ptyxis",
    "kgx",
    "urxvt",
    "rxvt",
    "termit",
    "Eterm",
    "aterm",
    "uxterm",
    "xterm",
    "lxterminal",
    "st",
    "lilyterm",
];

const EDITORS: [&str; 13] =
    ["nano", "nvim", "vim", "vi", "emacs", "pico", "qe", "mg", "jed", "gedit", "mousepad", "mcedit", "gvim"];

const PAGERS: [&str; 4] = ["less", "most", "w3m", "i3-sensible-editor"];

fn is_executable(path: &Path) -> bool {
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The executables called `name` in `PATH`, in its order.
fn in_path(name: &OsStr) -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).map(|dir| dir.join(name)).filter(|p| is_executable(p)).collect()
}

/// Whether `PATH` has an executable called `program` (or `program` is the path of one), like `command -v`.
fn is_installed(program: &OsStr) -> bool {
    if program.as_encoded_bytes().contains(&b'/') {
        return is_executable(Path::new(program));
    }
    !program.is_empty() && !in_path(program).is_empty()
}

/// The program called `name` that this one stands in for.
fn find_real(name: &str) -> Option<PathBuf> {
    let this = std::env::current_exe().ok();
    in_path(OsStr::new(name)).into_iter().find(|p| p.canonicalize().ok() != this)
}

/// Replaces this process; only returns if that fails.
fn exec(mut command: Command) -> ExitCode {
    let error = command.exec();
    eprintln!("ri3-compat: cannot run {}: {error}", command.get_program().display());
    ExitCode::FAILURE
}

/// Shows `message` to the user. There may be no terminal to read it in.
fn nag(message: &str) -> ExitCode {
    eprintln!("{message}");
    let mut nagbar = Command::new("i3-nagbar");
    nagbar.args(["-m", message]);
    exec(nagbar)
}

/// The programs named by `variables`, then `fallbacks`: runs the first one that is installed.
fn run_first(variables: &[&str], fallbacks: &[&str], args: impl Iterator<Item = OsString>, what: &str) -> ExitCode {
    let chosen = variables.iter().filter_map(std::env::var_os).chain(fallbacks.iter().map(OsString::from));
    match chosen.into_iter().find(|program| is_installed(program)) {
        Some(program) => {
            let mut command = Command::new(program);
            command.args(args);
            exec(command)
        }
        None => nag(&format!("ri3 could not find {what}. Please install one.")),
    }
}

/// Runs a Chromium-family browser in an agent session with `--force-renderer-accessibility` so web page DOMs are
/// exposed over AT-SPI even on `at-spi2-core` versions without `ScreenReaderEnabled`.
fn chromium_a11y(name: &str, args: impl Iterator<Item = OsString>) -> ExitCode {
    let Some(program) = find_real(name) else {
        eprintln!("{name}: not installed");
        return ExitCode::from(127);
    };
    let args: Vec<OsString> = args.collect();
    let skip_flag = args.iter().any(|a| {
        let s = a.to_string_lossy();
        s == "--force-renderer-accessibility"
            || s.starts_with("--force-renderer-accessibility=")
            || matches!(s.as_ref(), "--version" | "--product-version" | "--help" | "-h")
    });
    let mut command = Command::new(program);
    if !skip_flag {
        command.arg("--force-renderer-accessibility");
    }
    command.args(args);
    exec(command)
}

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let name = args.next().unwrap_or_default();
    match Path::new(&name).file_name().and_then(OsStr::to_str) {
        Some("i3-sensible-terminal") => run_first(&["TERMINAL"], &TERMINALS, args, "a terminal emulator"),
        Some("i3-sensible-editor") => run_first(&["VISUAL", "EDITOR"], &EDITORS, args, "a text editor"),
        Some("i3-sensible-pager") => {
            // Options that make less quit as soon as it showed a short file.
            if let Ok(less) = std::env::var("LESS")
                && less.contains(['E', 'F'])
            {
                // Safety: there is only one thread.
                unsafe { std::env::set_var("LESS", less.replace(['E', 'F'], "")) };
            }
            run_first(&["PAGER"], &PAGERS, args, "a pager")
        }
        Some("i3lock") => {
            let args = match i3lock::swaylock_args(args.map(|a| a.to_string_lossy().into_owned())) {
                Ok(args) => args,
                Err(problem) => {
                    eprintln!("i3lock: {problem}");
                    return ExitCode::FAILURE;
                }
            };
            if !is_installed(OsStr::new("swaylock")) {
                return nag("The screen was not locked: i3lock needs X11. Install swaylock, ri3 runs it instead.");
            }
            let mut swaylock = Command::new("swaylock");
            swaylock.args(args);
            exec(swaylock)
        }
        Some("nm-applet") => tray::nm_applet(args),
        Some("pasystray") => tray::pasystray(args),
        Some(
            browser @ ("chromium"
            | "chromium-browser"
            | "google-chrome"
            | "google-chrome-stable"
            | "brave"
            | "vivaldi-stable"),
        ) => chromium_a11y(browser, args),
        _ => {
            eprintln!(
                "ri3-compat stands in for other programs on ri3, depending on the name it is started by:\n\
                 i3-sensible-terminal, i3-sensible-editor, i3-sensible-pager, i3lock (runs swaylock),\n\
                 nm-applet (with --indicator), pasystray (only if it can show its icon)"
            );
            ExitCode::from(2)
        }
    }
}
