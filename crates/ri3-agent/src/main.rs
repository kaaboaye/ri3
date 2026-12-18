//! `ri3-agent`: Computer Use for AI agents in ri3.
//!
//! Every agent works in its own session: a separate ri3 shown as a window in the user's ri3, with its own
//! keyboard/pointer focus, clipboard and D-Bus, so it never disturbs the user.
//!
//!     ri3-agent session start NAME | stop NAME | list
//!     ri3-agent [--session NAME] ACTION [ARGS…]       (or set RI3_AGENT_SESSION)
//!     ri3-agent [--session NAME] mcp                  (MCP server on stdio)

mod actions;
mod mcp;
mod secret;
mod session;
mod timings;

use std::io::Read;
use std::process::ExitCode;

use serde_json::{Value, json};

const USAGE: &str = "\
usage: ri3-agent session start NAME | session stop NAME | session list
       ri3-agent [--session NAME] ACTION [ARGS...]
       ri3-agent [--session NAME] mcp

actions (coordinates are pixels of the session's screenshots):
  screenshot [-o FILE] [--scale S] [--settle MODE]
                                       save a PNG and print its path and size (scale 0.25-1.0, default 1.0); it waits
                                       for the app's reaction (MODE reaction, the default), only for what it drew for
                                       the input (input), or not at all (none)
  zoom X0 Y0 X1 Y1 [-o FILE] [--settle MODE]
                                       full-resolution crop of a region
  left_click|right_click|middle_click|double_click|triple_click [X Y] [--mod ctrl+shift]
  left_click_drag X0 Y0 X1 Y1
  mouse_move X Y
  left_mouse_down|left_mouse_up [X Y] [--mod super]
  cursor_position
  scroll X Y up|down|left|right [AMOUNT]
  type TEXT...                         type text (any Unicode)
  type --stdin                         type text read from stdin (keeps secrets out of command lines)
  type --command [--timeout S] PROGRAM [ARGS...]
                                       type what a program prints, e.g. `op read op://…`, into the window that has the
                                       focus now; nothing of it is printed, also not when it fails
  key COMBO [--repeat N]               e.g. Return, ctrl+l, ctrl+shift+t
  hold_key COMBO SECONDS
  wait SECONDS
  launch COMMAND...                    start a program in the session; prints the windows it opened, or why it failed
  i3_command COMMAND...                run i3 commands in the session (not in the user's ri3)
  windows                              list the session's windows, and whether the user is in control
  session_status                       who is in control, the screen size, the focused window, how still the picture is
  wait_for_control [SECONDS]           wait until the user is no longer in control (default 60 s)
  wait_for_window [--title T] [--app-id A] [--regex] [--focused] [--timeout S]
                                       wait until a matching window is open and drawn
  expect_focus [--title T] [--app-id A] [--regex]
                                       succeed only if the focused window matches (else code focus_changed)
  wait_for_change X0 Y0 X1 Y1 [--timeout S]
                                       wait until pixels in the region change (without one: anything on the screen,
                                       even a blinking text cursor)
  wait_for_idle [--timeout S]          wait until the focused window took all input and drew nothing for 0.25 s
  batch [-o FILE]                      run the actions in the JSON on stdin, in one go; stops at the first that fails:
                                       {\"actions\": [{\"action\": \"key\", \"text\": \"ctrl+l\"}, …], \"screenshot\": true}
                                       (\"settle\": \"input\" for a quicker picture after typing or scrolling)

  user-screenshot [-o FILE]            screenshot of the user's own screen (not a session; for tests)

Failures print {\"success\": false, \"error\": …, \"code\": …} and end with status 1. The codes are in the guide.

The session comes from --session or $RI3_AGENT_SESSION.";

fn fail(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("ri3-agent: {message}");
    ExitCode::FAILURE
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn num(s: Option<&String>) -> Option<i64> {
    s?.parse().ok()
}

fn print_reply(reply: &Value) -> ExitCode {
    println!("{reply}");
    if reply["success"] == true { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Saves the image of a screenshot, zoom or batch reply and replaces the data with the file path.
fn save_image(mut reply: Value, file: Option<String>, session: &str) -> ExitCode {
    if reply.get("png").is_none() {
        return print_reply(&reply);
    }
    let png = match session::decode_png(&reply) {
        Ok(p) => p,
        Err(e) => return print_reply(&e.reply()),
    };
    let path = file.map(Into::into).unwrap_or_else(|| session::default_screenshot_path(session));
    if let Err(e) = std::fs::write(&path, png) {
        return fail(format!("{}: {e}", path.display()));
    }
    reply.as_object_mut().map(|reply| reply.remove("png"));
    reply["file"] = json!(path);
    print_reply(&reply)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut session = std::env::var(session::SESSION_ENV).ok();
    if let Some(i) = args.iter().position(|a| a == "--session") {
        if i + 1 >= args.len() {
            return usage();
        }
        session = Some(args.remove(i + 1));
        args.remove(i);
    }
    let Some(action) = args.first().cloned() else { return usage() };
    let rest = &args[1..];

    match action.as_str() {
        "-h" | "--help" | "help" => {
            println!("{USAGE}{}", ri3_ipc::guide_hint());
            return ExitCode::SUCCESS;
        }
        "session" => {
            let reply = match (rest.first().map(String::as_str), rest.get(1)) {
                (Some("start"), Some(name)) => session::start(name),
                (Some("stop"), Some(name)) => session::stop(name),
                (Some("list"), None) => session::to_main(json!({ "action": "session_list" })),
                _ => return usage(),
            };
            return match reply {
                Ok(r) => print_reply(&r),
                Err(e) => print_reply(&e.reply()),
            };
        }
        "mcp" => return mcp::serve(session),
        "user-screenshot" => {
            let file = rest.iter().position(|a| a == "-o").and_then(|i| rest.get(i + 1)).cloned();
            return match session::to_main(json!({ "action": "screenshot" })) {
                Ok(reply) => save_image(reply, file, "user"),
                Err(e) => print_reply(&e.reply()),
            };
        }
        _ => {}
    }

    let Some(session) = session else {
        return fail("no session: pass --session NAME or set RI3_AGENT_SESSION");
    };
    let mut output_file = None;
    let mut rest: Vec<String> = rest.to_vec();
    if let Some(i) = rest.iter().position(|a| a == "-o") {
        if i + 1 >= rest.len() {
            return usage();
        }
        output_file = Some(rest.remove(i + 1));
        rest.remove(i);
    }

    let mut settle = None;
    if matches!(action.as_str(), "screenshot" | "zoom")
        && let Some(i) = rest.iter().position(|a| a == "--settle")
    {
        if i + 1 >= rest.len() {
            return usage();
        }
        settle = Some(rest.remove(i + 1));
        rest.remove(i);
    }

    let params = match action.as_str() {
        "screenshot" => {
            if let Some(i) = rest.iter().position(|a| a == "--scale") {
                let Some(scale) = rest.get(i + 1).and_then(|s| s.parse::<f64>().ok()) else { return usage() };
                if rest.len() != 2 {
                    return usage();
                }
                json!({ "scale": scale })
            } else if rest.is_empty() {
                json!({})
            } else {
                return usage();
            }
        }
        "wait_for_idle" => match (rest.first().map(String::as_str), rest.get(1).and_then(|s| s.parse::<f64>().ok())) {
            (Some("--timeout"), Some(secs)) if rest.len() == 2 => json!({ "timeout": secs }),
            (None, _) => json!({}),
            _ => return usage(),
        },
        "cursor_position" | "windows" | "session_status" => json!({}),
        "wait_for_control" => match rest.first().map(|s| s.parse::<f64>()) {
            Some(Ok(secs)) => json!({ "timeout": secs }),
            Some(Err(_)) => return usage(),
            None => json!({}),
        },
        "wait_for_window" | "expect_focus" => {
            let mut p = json!({});
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--title" => {
                        let Some(v) = rest.get(i + 1) else { return usage() };
                        p["title"] = json!(v);
                        i += 2;
                    }
                    "--app-id" => {
                        let Some(v) = rest.get(i + 1) else { return usage() };
                        p["app_id"] = json!(v);
                        i += 2;
                    }
                    "--regex" => {
                        p["regex"] = json!(true);
                        i += 1;
                    }
                    "--focused" if action == "wait_for_window" => {
                        p["focused"] = json!(true);
                        i += 1;
                    }
                    "--timeout" if action == "wait_for_window" => {
                        let Some(secs) = rest.get(i + 1).and_then(|s| s.parse::<f64>().ok()) else { return usage() };
                        p["timeout"] = json!(secs);
                        i += 2;
                    }
                    _ => return usage(),
                }
            }
            p
        }
        "wait_for_change" => {
            let mut p = json!({});
            let mut rest = rest.clone();
            if let Some(i) = rest.iter().position(|a| a == "--timeout") {
                let Some(secs) = rest.get(i + 1).and_then(|s| s.parse::<f64>().ok()) else { return usage() };
                p["timeout"] = json!(secs);
                rest.remove(i + 1);
                rest.remove(i);
            }
            match (num(rest.first()), num(rest.get(1)), num(rest.get(2)), num(rest.get(3))) {
                (Some(a), Some(b), Some(c), Some(d)) if rest.len() == 4 => p["region"] = json!([a, b, c, d]),
                (None, None, None, None) if rest.is_empty() => {}
                _ => return usage(),
            }
            p
        }
        "batch" => {
            let mut input = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut input) {
                return fail(e);
            }
            match serde_json::from_str::<Value>(&input) {
                Ok(actions @ Value::Array(_)) => json!({ "actions": actions }),
                Ok(batch @ Value::Object(_)) => batch,
                _ => return fail("batch reads JSON from stdin: a list of actions, or {\"actions\": […], \"screenshot\": true}"),
            }
        }
        "zoom" => match (num(rest.first()), num(rest.get(1)), num(rest.get(2)), num(rest.get(3))) {
            (Some(a), Some(b), Some(c), Some(d)) => json!({ "region": [a, b, c, d] }),
            _ => return usage(),
        },
        "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" | "left_mouse_down"
        | "left_mouse_up" => {
            let mut p = json!({});
            let mut rest = rest.clone();
            if let Some(i) = rest.iter().position(|a| a == "--mod") {
                if i + 1 >= rest.len() {
                    return usage();
                }
                p["text"] = json!(rest.remove(i + 1));
                rest.remove(i);
            }
            match (num(rest.first()), num(rest.get(1))) {
                (Some(x), Some(y)) => p["coordinate"] = json!([x, y]),
                (None, None) if rest.is_empty() => {}
                _ => return usage(),
            }
            p
        }
        "mouse_move" => match (num(rest.first()), num(rest.get(1))) {
            (Some(x), Some(y)) => json!({ "coordinate": [x, y] }),
            _ => return usage(),
        },
        "left_click_drag" => match (num(rest.first()), num(rest.get(1)), num(rest.get(2)), num(rest.get(3))) {
            (Some(a), Some(b), Some(c), Some(d)) => json!({ "start_coordinate": [a, b], "coordinate": [c, d] }),
            _ => return usage(),
        },
        "scroll" => match (num(rest.first()), num(rest.get(1)), rest.get(2)) {
            (Some(x), Some(y), Some(dir)) => {
                json!({ "coordinate": [x, y], "scroll_direction": dir, "scroll_amount": num(rest.get(3)).unwrap_or(3) })
            }
            _ => return usage(),
        },
        "type" if rest.first().map(String::as_str) == Some("--command") => {
            let mut command = &rest[1..];
            let mut p = json!({});
            if command.first().map(String::as_str) == Some("--timeout") {
                let Some(secs) = command.get(1).and_then(|s| s.parse::<f64>().ok()) else { return usage() };
                p["timeout"] = json!(secs);
                command = &command[2..];
            }
            if command.is_empty() {
                return usage();
            }
            p["from_command"] = json!(command);
            p
        }
        "type" => {
            if rest.first().map(String::as_str) == Some("--stdin") {
                let mut text = String::new();
                if let Err(e) = std::io::stdin().read_to_string(&mut text) {
                    return fail(e);
                }
                json!({ "text": text })
            } else if rest.is_empty() {
                return usage();
            } else {
                json!({ "text": rest.join(" ") })
            }
        }
        "key" => {
            let Some(combo) = rest.first() else { return usage() };
            let repeat = match rest.iter().position(|a| a == "--repeat") {
                Some(i) => num(rest.get(i + 1)).unwrap_or(1),
                None => 1,
            };
            json!({ "text": combo, "repeat": repeat })
        }
        "hold_key" => match (rest.first(), rest.get(1).and_then(|s| s.parse::<f64>().ok())) {
            (Some(combo), Some(secs)) => json!({ "text": combo, "duration": secs }),
            _ => return usage(),
        },
        "wait" => match rest.first().and_then(|s| s.parse::<f64>().ok()) {
            Some(secs) => json!({ "duration": secs }),
            None => return usage(),
        },
        "launch" | "i3_command" => {
            if rest.is_empty() {
                return usage();
            }
            json!({ "command": rest.join(" ") })
        }
        _ => return usage(),
    };
    let mut params = params;
    if let Some(settle) = settle {
        params["settle"] = json!(settle);
    }

    match actions::run(&session, &action, &params) {
        Ok(reply) if matches!(action.as_str(), "screenshot" | "zoom" | "batch") => save_image(reply, output_file, &session),
        Ok(reply) => print_reply(&reply),
        Err(mut e) => {
            if e.code == "no_session" {
                e.message.push_str(&format!("; start it with `ri3-agent session start {session}`"));
            }
            print_reply(&e.reply())
        }
    }
}
