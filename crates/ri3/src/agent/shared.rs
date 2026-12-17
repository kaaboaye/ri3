//! What of the user's runtime directory (`$XDG_RUNTIME_DIR`) a session sees.
//!
//! Services like 1Password, ssh-agent, gpg-agent, PipeWire or podman are found by their sockets there, and no list of them
//! would ever be complete. So a session gets everything, except for a few things that are known not to work in two places
//! ([`is_desktops_own`]):
//!
//! - Directories are the session's own, and every socket and file in them is a link to the user's. A program that replaces
//!   a socket, as a daemon does that is started a second time, replaces the link, and the user's stays. Daemons that check
//!   a lock or pid file first see that they are running already.
//! - What appears later, like the sockets of an app the user starts after the session, is linked as it appears, and links
//!   go away with what they lead to, so a program in the session can take the place. What the session made itself is never
//!   touched.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

/// Directories further down are linked as a whole.
const DEPTH: usize = 3;

/// Whether something in the runtime directory belongs to the user's desktop itself and is not for a session, which has its
/// own or does without.
fn is_desktops_own(name: &str) -> bool {
    match name {
        // The session bus, the files of services it started, and the services systemd runs for the user.
        "bus" | "dbus-1" | "systemd" => true,
        // Mounts of services that a session must not mount over: the document portal and GNOME's virtual file systems.
        "doc" | "gvfs" | "gvfsd" => true,
        // Announces changes of settings on the user's bus.
        "dconf" => true,
        // An app started in the session would hand its window over to the one that runs on the user's desktop, or not open
        // at all.
        "qutebrowser" | "rofi.pid" => true,
        // VS Code and its relatives, likewise.
        name if name.starts_with("vscode-") && name.ends_with("-main.sock") => true,
        // Displays, the accessibility buses, and ri3 itself.
        name => name == "ri3" || name.starts_with("wayland-") || name.starts_with("at-spi"),
    }
}

/// Keeps a session's directory in line with the user's.
pub struct Shared {
    users: PathBuf,
    sessions: PathBuf,
    inotify: OwnedFd,
}

impl Shared {
    pub fn new(users: &Path, sessions: &Path) -> io::Result<Shared> {
        // Safety: a system call without pointers, whose result nobody else owns.
        let inotify = unsafe {
            let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        Ok(Shared { users: users.into(), sessions: sessions.into(), inotify })
    }

    /// Readable when something in the user's directory came or went.
    pub fn changes(&self) -> &OwnedFd {
        &self.inotify
    }

    /// Links what is new and removes the links to what is gone.
    pub fn update(&self) {
        let mut buffer = [0u8; 4096];
        // Which changes there were does not matter. Safety: reads into a buffer of that size.
        while unsafe { libc::read(self.inotify.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
        let mounts = super::supervisor::mounts_below(&self.users);
        if let Err(err) = self.update_directory(Path::new(""), &mounts, DEPTH) {
            tracing::warn!(%err, "cannot share the user's runtime directory with the session");
        }
    }

    fn update_directory(&self, below: &Path, mounts: &[PathBuf], depth: usize) -> io::Result<()> {
        let (users, sessions) = (self.users.join(below), self.sessions.join(below));
        // Before looking, so nothing is missed in between. Watching a directory again changes nothing.
        self.watch(&users);
        for entry in std::fs::read_dir(&sessions)?.flatten() {
            let is_ours = std::fs::read_link(entry.path()).is_ok_and(|target| target == users.join(entry.file_name()));
            if is_ours && users.join(entry.file_name()).symlink_metadata().is_err() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        for entry in std::fs::read_dir(&users)?.flatten() {
            let name = entry.file_name();
            if below == Path::new("") && is_desktops_own(&name.to_string_lossy()) {
                continue;
            }
            let (target, link) = (users.join(&name), sessions.join(&name));
            // A file system somebody mounted is not looked into: it may not answer.
            let is_directory = entry.file_type().is_ok_and(|t| t.is_dir()) && depth > 1 && !mounts.contains(&target);
            if !is_directory {
                // Not if something is there, be it this link or what the session made.
                let _ = symlink(target, link);
                continue;
            }
            if link.symlink_metadata().is_err() {
                let mode = entry.metadata().map_or(0o700, |m| m.permissions().mode() & 0o777);
                std::fs::DirBuilder::new().mode(mode | 0o700).create(&link)?;
            }
            if link.symlink_metadata()?.is_dir() {
                // It may be gone already, or closed to this user.
                let _ = self.update_directory(&below.join(&name), mounts, depth - 1);
            }
        }
        Ok(())
    }

    fn watch(&self, directory: &Path) {
        let Ok(path) = CString::new(directory.as_os_str().as_bytes()) else { return };
        let changes = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_ONLYDIR;
        // Safety: the path is a C string that outlives the call.
        unsafe { libc::inotify_add_watch(self.inotify.as_raw_fd(), path.as_ptr(), changes) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};

    struct Directories(PathBuf);

    impl Directories {
        fn new(name: &str) -> (Directories, PathBuf, PathBuf) {
            let root = std::env::temp_dir().join(format!("ri3-shared-{name}-{}", std::process::id()));
            let (users, session) = (root.join("users"), root.join("users/ri3/session-x"));
            std::fs::create_dir_all(&session).unwrap();
            (Directories(root), users, session)
        }
    }

    impl Drop for Directories {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sockets_are_found_whenever_they_appear() {
        let (_root, users, session) = Directories::new("later");
        let _before = UnixListener::bind(users.join("before.sock")).unwrap();
        let shared = Shared::new(&users, &session).unwrap();
        shared.update();
        assert!(UnixStream::connect(session.join("before.sock")).is_ok());

        std::fs::create_dir(users.join("app")).unwrap();
        shared.update();
        let after = UnixListener::bind(users.join("app/after.sock")).unwrap();
        shared.update();
        assert!(UnixStream::connect(session.join("app/after.sock")).is_ok());
        assert!(session.join("app").symlink_metadata().unwrap().is_dir(), "the directory is the session's own");

        drop(after);
        std::fs::remove_file(users.join("app/after.sock")).unwrap();
        shared.update();
        assert!(session.join("app/after.sock").symlink_metadata().is_err());
    }

    #[test]
    fn a_second_daemon_does_not_take_the_users_socket() {
        let (_root, users, session) = Directories::new("daemon");
        std::fs::create_dir(users.join("darkman")).unwrap();
        let _users = UnixListener::bind(users.join("darkman/control.sock")).unwrap();
        let shared = Shared::new(&users, &session).unwrap();
        shared.update();
        std::fs::remove_file(session.join("darkman/control.sock")).unwrap();
        let _sessions = UnixListener::bind(session.join("darkman/control.sock")).unwrap();
        shared.update();
        assert!(UnixStream::connect(users.join("darkman/control.sock")).is_ok());
        assert!(std::fs::read_link(session.join("darkman/control.sock")).is_err(), "the session keeps its own");
    }

    #[test]
    fn what_belongs_to_the_desktop_is_left_out() {
        let (_root, users, session) = Directories::new("own");
        for name in ["bus", "wayland-1", "wayland-1.lock", "vscode-1234-1.15-main.sock", "op-daemon.sock", "vscode-git-1.sock"] {
            std::fs::write(users.join(name), "").unwrap();
        }
        for name in ["at-spi2-X", "dconf", "pulse"] {
            std::fs::create_dir(users.join(name)).unwrap();
        }
        Shared::new(&users, &session).unwrap().update();
        let mut names: Vec<_> = std::fs::read_dir(&session).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["op-daemon.sock", "pulse", "vscode-git-1.sock"]);
    }
}
