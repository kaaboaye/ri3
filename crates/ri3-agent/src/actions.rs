//! The Computer Use actions, shared by the CLI and the MCP server. Names and parameters follow Anthropic's
//! computer-use toolset so harnesses can map them one to one.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::session::to_session;

/// Pause before screenshots so the previous action's result is on screen.
const SETTLE_MS: u64 = 250;

/// `launch` watches what it started for so long: until a window opens, and after the command ended successfully without
/// one, as when it hands over to an app that runs already.
const LAUNCH: Duration = Duration::from_secs(5);
const HANDED_OVER: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(50);

/// Long texts are typed in pieces of so many characters, with a pause between them: an app that does not keep up
/// with its input loses its connection.
const PIECE: usize = 200;
const PIECE_PAUSE: Duration = Duration::from_millis(40);

pub struct Action {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON schema of the parameters (besides `session`).
    pub params: fn() -> Value,
    /// Those it does not work without.
    pub required: &'static [&'static str],
}

fn coordinate(description: &str) -> Value {
    json!({ "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2, "description": description })
}

fn none() -> Value {
    json!({})
}

fn click() -> Value {
    json!({
        "coordinate": coordinate("[x, y] in screenshot pixels; omit to click where the pointer is"),
        "text": { "type": "string", "description": "modifiers to hold, e.g. \"ctrl\" or \"ctrl+shift\"" },
    })
}

fn at() -> Value {
    json!({ "coordinate": coordinate("[x, y] in screenshot pixels") })
}

pub const ACTIONS: &[Action] = &[
    Action { name: "screenshot", description: "Take a screenshot of the session. Coordinates of all other actions are pixels of this image.", params: none, required: &[] },
    Action {
        name: "zoom",
        description: "Screenshot of a region at full resolution, for reading small text.",
        params: || json!({ "region": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4, "description": "[x0, y0, x1, y1] in screenshot pixels" } }),
        required: &["region"],
    },
    Action { name: "left_click", description: "Click the left mouse button.", params: click, required: &[] },
    Action { name: "right_click", description: "Click the right mouse button.", params: click, required: &[] },
    Action { name: "middle_click", description: "Click the middle mouse button.", params: click, required: &[] },
    Action { name: "double_click", description: "Double-click the left mouse button.", params: click, required: &[] },
    Action { name: "triple_click", description: "Triple-click the left mouse button.", params: click, required: &[] },
    Action {
        name: "left_click_drag",
        description: "Press the left button at start_coordinate, drag to coordinate, release.",
        params: || json!({ "start_coordinate": coordinate("[x, y] where the drag starts"), "coordinate": coordinate("[x, y] where it ends") }),
        required: &["start_coordinate", "coordinate"],
    },
    Action { name: "mouse_move", description: "Move the pointer.", params: at, required: &["coordinate"] },
    Action { name: "left_mouse_down", description: "Press the left button (and keep it pressed).", params: click, required: &[] },
    Action { name: "left_mouse_up", description: "Release the left button.", params: click, required: &[] },
    Action { name: "cursor_position", description: "Where the pointer is, in screenshot pixels.", params: none, required: &[] },
    Action {
        name: "scroll",
        description: "Scroll the mouse wheel.",
        params: || json!({
            "coordinate": coordinate("[x, y] to scroll at; optional"),
            "scroll_direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
            "scroll_amount": { "type": "integer", "description": "wheel clicks, default 3" },
        }),
        required: &["scroll_direction"],
    },
    Action {
        name: "type",
        description: "Type text into the focused window. Any Unicode works, regardless of the keyboard layout; only emoji do not \
                      arrive in Chromium and Electron apps yet. Line ends and tabs press Return and Tab.",
        params: || json!({ "text": { "type": "string" } }),
        required: &["text"],
    },
    Action {
        name: "key",
        description: "Press a key or combination, e.g. \"Return\", \"ctrl+l\", \"ctrl+shift+t\", \"alt+F4\".",
        params: || json!({ "text": { "type": "string" }, "repeat": { "type": "integer", "description": "1-100, default 1" } }),
        required: &["text"],
    },
    Action {
        name: "hold_key",
        description: "Hold a key or combination down for a number of seconds.",
        params: || json!({ "text": { "type": "string" }, "duration": { "type": "number", "description": "seconds" } }),
        required: &["text", "duration"],
    },
    Action { name: "wait", description: "Wait for a number of seconds.", params: || json!({ "duration": { "type": "number", "description": "seconds" } }), required: &["duration"] },
    Action {
        name: "launch",
        description: "Start a program inside the session (shell command), e.g. \"chromium https://example.com\". Returns the \
                      windows it opened within a few seconds, or the exit status and the end of its output if it failed.",
        params: || json!({ "command": { "type": "string" } }),
        required: &["command"],
    },
    Action {
        name: "i3_command",
        description: "Run i3 commands in the session's own window manager, which never affects the user's: e.g. \
                      \"[class=\\\"foot\\\"] focus\", \"floating toggle\", \"layout splith\", \"kill\". Windows open tabbed, \
                      each with the whole screen.",
        params: || json!({ "command": { "type": "string" } }),
        required: &["command"],
    },
    Action { name: "windows", description: "List the session's windows: app id, title, focus, visibility, geometry in screenshot pixels.", params: none, required: &[] },
];

pub fn find(name: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|a| a.name == name)
}

/// Runs an action against a session. `hold_key` and `wait` are timed here so ri3 never blocks.
pub fn run(session: &str, name: &str, params: &Value) -> Result<Value, String> {
    let mut request = params.clone();
    if !request.is_object() {
        request = json!({});
    }
    match name {
        "wait" => {
            let secs = params["duration"].as_f64().unwrap_or(1.0).clamp(0.0, 60.0);
            std::thread::sleep(Duration::from_secs_f64(secs));
            Ok(json!({ "success": true }))
        }
        "hold_key" => {
            let text = params["text"].as_str().ok_or("hold_key needs text")?;
            let secs = params["duration"].as_f64().unwrap_or(1.0).clamp(0.0, 60.0);
            let down = to_session(session, json!({ "action": "key_down", "text": text }))?;
            if down["success"] != true {
                return Ok(down);
            }
            std::thread::sleep(Duration::from_secs_f64(secs));
            to_session(session, json!({ "action": "key_up", "text": text }))
        }
        "type" => {
            let text = params["text"].as_str().ok_or("type needs text")?.replace("\r\n", "\n");
            let text: Vec<char> = text.chars().collect();
            let mut typed = 0;
            for piece in text.chunks(PIECE) {
                if typed > 0 {
                    std::thread::sleep(PIECE_PAUSE);
                }
                let request = json!({ "action": "type", "text": piece.iter().collect::<String>() });
                let mut reply = to_session(session, request)?;
                if reply["success"] != true {
                    if typed > 0 {
                        reply["typed"] = json!(typed);
                    }
                    return Ok(reply);
                }
                typed += piece.len();
            }
            Ok(json!({ "success": true }))
        }
        "launch" => {
            request["action"] = json!("launch");
            let reply = to_session(session, request)?;
            // Without a number it did not start, or the session is from before they had some.
            match reply["launch"].as_u64() {
                Some(id) => follow_launch(session, id),
                None => Ok(reply),
            }
        }
        "screenshot" | "zoom" => {
            // Give apps a moment to redraw after the previous action, so the image shows its result.
            std::thread::sleep(Duration::from_millis(SETTLE_MS));
            request["action"] = json!(name);
            to_session(session, request)
        }
        _ => {
            request["action"] = json!(name);
            to_session(session, request)
        }
    }
}

/// Waits a moment for what becomes of a program: windows, or a failure.
fn follow_launch(session: &str, id: u64) -> Result<Value, String> {
    let started = Instant::now();
    let mut ended: Option<Instant> = None;
    loop {
        let mut status = to_session(session, json!({ "action": "launch_status", "launch": id }))?;
        if status["success"] != true {
            return Ok(status);
        }
        let exit_status = status["exit_status"].as_i64();
        let output = status["output"].take();
        if let Some(code) = exit_status.filter(|code| *code != 0) {
            let reason = output.as_str().and_then(|text| text.trim_end().lines().last()).unwrap_or("it said nothing");
            let error = format!("the command failed with exit status {code}: {reason}");
            return Ok(json!({ "success": false, "error": error, "exit_status": code, "output": output }));
        }
        if status["windows"].as_array().is_some_and(|windows| !windows.is_empty()) {
            return Ok(json!({ "success": true, "windows": status["windows"] }));
        }
        // Programs it left in the background may still open one.
        if exit_status.is_some() && status["background"] != true {
            ended.get_or_insert_with(Instant::now);
        }
        if started.elapsed() >= LAUNCH || ended.is_some_and(|at| at.elapsed() >= HANDED_OVER) {
            let running = ended.is_none();
            return Ok(json!({ "success": true, "windows": [], "running": running, "output": output }));
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_parameters_exist() {
        for action in ACTIONS {
            let params = (action.params)();
            assert!(action.required.iter().all(|name| params.get(name).is_some()), "{}", action.name);
        }
    }
}
