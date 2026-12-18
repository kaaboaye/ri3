//! Names i3 configs and scripts know, for the programs that do their job on ri3.
//!
//! An exit binding runs `i3-nagbar`, scripts call `i3-msg`, the default config starts `i3-sensible-terminal`. ri3
//! makes a directory with links of these names and puts it first in the `PATH` of everything it starts (its own
//! environment, systemd's and D-Bus's stay as they are). So configs work unchanged, also without i3 installed,
//! and the X11 versions never get in the way. The directory belongs to one Wayland socket and is rewritten when ri3
//! starts, so it always leads to the programs of the ri3 that runs there. ri3's own programs are in it too, so a
//! config can use `ri3-msg` when ri3 runs from a build tree.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The name programs are started by, and the program.
const STAND_INS: [(&str, &str); 13] = [
    ("i3-msg", "ri3-msg"),
    ("i3-nagbar", "ri3-nagbar"),
    ("i3bar", "ri3-bar"),
    ("i3-sensible-terminal", "ri3-compat"),
    ("i3-sensible-editor", "ri3-compat"),
    ("i3-sensible-pager", "ri3-compat"),
    ("i3lock", "ri3-compat"),
    ("nm-applet", "ri3-compat"),
    ("pasystray", "ri3-compat"),
    ("ri3", "ri3"),
    ("ri3-msg", "ri3-msg"),
    ("ri3-nagbar", "ri3-nagbar"),
    ("ri3-agent", "ri3-agent"),
];

/// Chromium-family browsers in agent sessions: wrapped through `ri3-compat` so renderer accessibility is enabled
/// automatically without affecting the user's own session.
const AGENT_BROWSERS: [&str; 6] = [
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "brave",
    "vivaldi-stable",
];

/// A program of ri3's own: next to the running `ri3` (a build tree or an install prefix), else from `PATH`.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let sibling = crate::program().ok().map(|exe| exe.with_file_name(name));
    let path = std::env::var_os("PATH").unwrap_or_default();
    sibling.into_iter().chain(std::env::split_paths(&path).map(|dir| dir.join(name))).find(|p| p.is_file())
}

fn has_in_path(name: &str, skip: &Path) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).filter(|d| d != skip).any(|d| d.join(name).is_file())
}

/// Creates the links for the ri3 behind `wayland_socket` and returns their directory. Names whose program is not
/// installed are left out, so the real one is found.
pub fn install(wayland_socket: &OsStr, agent_session: bool) -> Option<PathBuf> {
    let mut name = OsString::from("bin-");
    name.push(wayland_socket);
    let dir = ri3_ipc::runtime_dir().join(name);
    let result = std::fs::create_dir_all(&dir).and_then(|()| {
        for (name, program) in STAND_INS {
            let link = dir.join(name);
            let _ = std::fs::remove_file(&link);
            // `PATH` may have this very directory, if ri3 was started by another one.
            match find_program(program).and_then(|p| p.canonicalize().ok()) {
                Some(program) => std::os::unix::fs::symlink(program, &link)?,
                None => tracing::warn!("{program} is not installed, so ri3 has no {name}"),
            }
        }
        if agent_session && let Some(compat) = find_program("ri3-compat").and_then(|p| p.canonicalize().ok()) {
            for browser in AGENT_BROWSERS {
                let link = dir.join(browser);
                let _ = std::fs::remove_file(&link);
                if has_in_path(browser, &dir) {
                    std::os::unix::fs::symlink(&compat, &link)?;
                }
            }
        }
        Ok(())
    });
    match result {
        Ok(()) => Some(dir),
        Err(err) => {
            tracing::warn!(?err, dir = %dir.display(), "cannot provide i3-msg, i3-nagbar and the like");
            None
        }
    }
}

/// `PATH` with `dir` first.
pub fn search_path(dir: &Path) -> OsString {
    prepend(dir, &std::env::var_os("PATH").unwrap_or_default())
}

fn prepend(dir: &Path, path: &OsStr) -> OsString {
    let rest = std::env::split_paths(path).filter(|p| p != dir && !p.as_os_str().is_empty());
    std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(rest)).unwrap_or_else(|_| path.to_os_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_the_directory_first_once() {
        let dir = Path::new("/run/user/1000/ri3/bin-wayland-1");
        assert_eq!(prepend(dir, OsStr::new("/usr/bin:/bin")), "/run/user/1000/ri3/bin-wayland-1:/usr/bin:/bin");
        assert_eq!(
            prepend(dir, OsStr::new("/a:/run/user/1000/ri3/bin-wayland-1:/b")),
            "/run/user/1000/ri3/bin-wayland-1:/a:/b"
        );
        assert_eq!(prepend(dir, OsStr::new("")), "/run/user/1000/ri3/bin-wayland-1");
    }
}
