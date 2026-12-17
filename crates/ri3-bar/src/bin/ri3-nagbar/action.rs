//! Running a button's command.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::args::Button;

/// Ends the names of the links that run a script, see [`run_script`].
const LINK_SUFFIX: &str = ".nagbar_cmd";

/// Starts a button's command, in a terminal if it is a `-b` button.
pub fn start(button: &Button) -> std::io::Result<()> {
    let mut command = Command::new("/bin/sh");
    if button.terminal {
        let link = script_link(&button.action)?;
        command.arg("-c").arg(r#"exec i3-sensible-terminal -e "$0""#).arg(link);
    } else {
        command.arg("-c").arg(&button.action);
    }
    command.stdin(Stdio::null());
    // It outlives the bar.
    command.process_group(0);
    let mut child = command.spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Terminals disagree on what may follow `-e`, and `$XDG_RUNTIME_DIR` may be mounted `noexec`. So like in i3 the
/// terminal gets a single word: a link to this program, next to the script that holds the command.
fn script_link(action: &str) -> std::io::Result<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let script = dir.join(format!("ri3-nagbar.{}.{}", std::process::id(), time.as_nanos()));
    let link = PathBuf::from(format!("{}{LINK_SUFFIX}", script.display()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&script)?;
    write!(file, "rm -f -- \"$0\"\n{action}\n")?;
    std::os::unix::fs::symlink(std::env::current_exe()?, &link)?;
    Ok(link)
}

/// Started through such a link, this program is just a shell running the script. Only returns if it is not.
pub fn run_script() {
    let Some(program) = std::env::args_os().next() else { return };
    let Some(script) = program.to_str().and_then(|p| p.strip_suffix(LINK_SUFFIX)) else { return };
    let _ = std::fs::remove_file(Path::new(&program));
    let error = Command::new("/bin/sh").arg(script).exec();
    eprintln!("ri3-nagbar: cannot run {script}: {error}");
    std::process::exit(1);
}
