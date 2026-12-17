//! The guide for AI agents that find themselves on a ri3 desktop: what it is, which tools work and how not to get in the
//! user's way. ri3 brings the text along and puts it next to its IPC socket, so it is there however ri3 was installed
//! and always describes the version that runs. `$RI3_DOCS`, `get_version` and the programs' `--help` lead to it.

use std::path::{Path, PathBuf};

pub const TEXT: &str = include_str!("../../../docs/for-agents.md");

/// Writes the guide and returns its path. All of the user's ri3s, agent sessions included, share the file.
/// [`remove`] goes with it.
pub fn install() -> Option<PathBuf> {
    let path = ri3_ipc::guide_path();
    // Written aside first: somebody may be reading.
    let new = path.with_extension(format!("{}.new", std::process::id()));
    let written = std::fs::create_dir_all(ri3_ipc::runtime_dir())
        .and_then(|()| std::fs::write(&new, TEXT))
        .and_then(|()| std::fs::rename(&new, &path));
    match written {
        Ok(()) => Some(path),
        Err(err) => {
            tracing::warn!(?err, path = %path.display(), "cannot write the guide for agents");
            None
        }
    }
}

/// Removes the guide when the last ri3 ends, the one with this socket. Agent sessions do not count: they end with it.
pub fn remove(ipc_socket: &Path) {
    let Ok(entries) = std::fs::read_dir(ri3_ipc::runtime_dir()) else { return };
    let another = entries
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("ipc-socket.") && e.path() != ipc_socket);
    if !another {
        let _ = std::fs::remove_file(ri3_ipc::guide_path());
    }
}
