//! `ri3-msg`: the same command line as `i3-msg`.
//!
//!     ri3-msg [-q] [-r] [-m] [-s socket] [-t type] [message]

use std::process::ExitCode;

use ri3_ipc::client::{Client, socket_path_from_env};
use ri3_ipc::{EVENT_MASK, MessageType};

const USAGE: &str = "usage: ri3-msg [-q] [-r] [-m] [-s socket] [-t type] [message]";

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn help() -> ExitCode {
    println!(
        "{USAGE}\n\n\
         Runs an i3 command in ri3 (`ri3-msg 'workspace 3'`) or asks for something:\n\
         \x20 -t get_tree | get_workspaces | get_outputs | get_marks | get_config | get_version |\n\
         \x20    get_bar_config | get_binding_modes | get_binding_state | send_tick | screencast |\n\
         \x20    screenshot | shortcuts | remote-desktop | input-capture | timings | frames\n\
         \x20 -t subscribe -m '[\"window\",\"workspace\"]'    follow events{}",
        ri3_ipc::guide_hint()
    );
    ExitCode::SUCCESS
}

fn message_type(name: &str) -> Option<u32> {
    use MessageType::*;
    let t = match name {
        "command" | "run_command" => RunCommand,
        "get_workspaces" => GetWorkspaces,
        "subscribe" => Subscribe,
        "get_outputs" => GetOutputs,
        "get_tree" => GetTree,
        "get_marks" => GetMarks,
        "get_bar_config" => GetBarConfig,
        "get_version" => GetVersion,
        "get_binding_modes" => GetBindingModes,
        "get_config" => GetConfig,
        "send_tick" => SendTick,
        "get_binding_state" => GetBindingState,
        // ri3 extension: screen casts and the share picker (`ri3-msg -t screencast '{"action":"pick","hint":"c"}'`).
        "screencast" => Ri3ScreenCast,
        // ri3 extension: the keys apps have everywhere.
        "shortcuts" => Ri3Shortcuts,
        // ri3 extension: apps that want a screenshot or a color.
        "screenshot" => Ri3Screenshot,
        // ri3 extension: RemoteDesktop portal sessions and consent prompt.
        "remote-desktop" => Ri3RemoteDesktop,
        // ri3 extension: InputCapture portal sessions and consent prompt.
        "input-capture" => Ri3InputCapture,
        // ri3 extension: how long the last changes took to get on screen, and what they waited for.
        "timings" => Ri3Timings,
        // ri3 extension: frames sent to each monitor, and how many ri3 drew anew.
        "frames" => Ri3Frames,
        // ri3 extension: night light, staying awake, screen casts: what the bar's controls show.
        "desktop" => Ri3Desktop,
        _ => return None,
    };
    Some(t as u32)
}

fn main() -> ExitCode {
    let mut quiet = false;
    let mut monitor = false;
    let mut socket = None;
    let mut kind = MessageType::RunCommand as u32;
    let mut words = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-q" | "--quiet" => quiet = true,
            "-r" | "--raw" => {}
            "-m" | "--monitor" => monitor = true,
            "-s" | "--socket" => socket = args.next(),
            "-t" | "--type" => match args.next().as_deref().and_then(message_type) {
                Some(t) => kind = t,
                None => return usage(),
            },
            "-h" | "--help" => return help(),
            "-v" | "--version" => {
                println!("ri3-msg {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => words.push(arg),
        }
    }
    let payload = words.join(" ");

    let Some(path) = socket.map(Into::into).or_else(socket_path_from_env) else {
        eprintln!("ri3-msg: cannot find the socket: set I3SOCK or pass -s");
        return ExitCode::FAILURE;
    };
    let mut client = match Client::connect(&path) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("ri3-msg: cannot connect to {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let reply = match client.request(kind, payload.as_bytes()) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("ri3-msg: {err}");
            return ExitCode::FAILURE;
        }
    };
    if !quiet {
        println!("{}", String::from_utf8_lossy(&reply));
    }

    // Like i3-msg: a failed command exits with 2.
    if kind == MessageType::RunCommand as u32 {
        let results: serde_json::Value = serde_json::from_slice(&reply).unwrap_or_default();
        let failed = results.as_array().is_some_and(|r| r.iter().any(|r| r["success"] == false));
        if failed {
            if let Some(parse_error) = results.as_array().and_then(|r| r.iter().find(|r| r["parse_error"] == true)) {
                eprintln!("ERROR: {}", parse_error["error"].as_str().unwrap_or(""));
            }
            return ExitCode::from(2);
        }
    }

    if monitor && kind == MessageType::Subscribe as u32 {
        loop {
            match client.next_event() {
                Ok((t, payload)) if t & EVENT_MASK != 0 => println!("{}", String::from_utf8_lossy(&payload)),
                Ok(_) => {}
                Err(_) => return ExitCode::SUCCESS,
            }
        }
    }
    ExitCode::SUCCESS
}
