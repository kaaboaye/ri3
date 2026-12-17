//! The Computer Use actions, shared by the CLI and the MCP server. Names and parameters follow Anthropic's
//! computer-use toolset so harnesses can map them one to one.

use serde_json::{Value, json};

/// Pause before screenshots so the previous action's result is on screen.
const SETTLE_MS: u64 = 250;

/// Long texts are typed in pieces of so many characters, with a pause between them: an app that does not keep up
/// with its input loses its connection.
const PIECE: usize = 200;
const PIECE_PAUSE: std::time::Duration = std::time::Duration::from_millis(40);

pub struct Action {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON schema of the parameters (besides `session`).
    pub params: fn() -> Value,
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
    Action { name: "screenshot", description: "Take a screenshot of the session. Coordinates of all other actions are pixels of this image.", params: none },
    Action {
        name: "zoom",
        description: "Screenshot of a region at full resolution, for reading small text.",
        params: || json!({ "region": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4, "description": "[x0, y0, x1, y1] in screenshot pixels" } }),
    },
    Action { name: "left_click", description: "Click the left mouse button.", params: click },
    Action { name: "right_click", description: "Click the right mouse button.", params: click },
    Action { name: "middle_click", description: "Click the middle mouse button.", params: click },
    Action { name: "double_click", description: "Double-click the left mouse button.", params: click },
    Action { name: "triple_click", description: "Triple-click the left mouse button.", params: click },
    Action {
        name: "left_click_drag",
        description: "Press the left button at start_coordinate, drag to coordinate, release.",
        params: || json!({ "start_coordinate": coordinate("[x, y] where the drag starts"), "coordinate": coordinate("[x, y] where it ends") }),
    },
    Action { name: "mouse_move", description: "Move the pointer.", params: at },
    Action { name: "left_mouse_down", description: "Press the left button (and keep it pressed).", params: click },
    Action { name: "left_mouse_up", description: "Release the left button.", params: click },
    Action { name: "cursor_position", description: "Where the pointer is, in screenshot pixels.", params: none },
    Action {
        name: "scroll",
        description: "Scroll the mouse wheel.",
        params: || json!({
            "coordinate": coordinate("[x, y] to scroll at; optional"),
            "scroll_direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
            "scroll_amount": { "type": "integer", "description": "wheel clicks, default 3" },
        }),
    },
    Action {
        name: "type",
        description: "Type text into the focused window. Any Unicode works, regardless of the keyboard layout.",
        params: || json!({ "text": { "type": "string" } }),
    },
    Action {
        name: "key",
        description: "Press a key or combination, e.g. \"Return\", \"ctrl+l\", \"ctrl+shift+t\", \"alt+F4\".",
        params: || json!({ "text": { "type": "string" }, "repeat": { "type": "integer", "description": "1-100, default 1" } }),
    },
    Action {
        name: "hold_key",
        description: "Hold a key or combination down for a number of seconds.",
        params: || json!({ "text": { "type": "string" }, "duration": { "type": "number", "description": "seconds" } }),
    },
    Action { name: "wait", description: "Wait for a number of seconds.", params: || json!({ "duration": { "type": "number", "description": "seconds" } }) },
    Action {
        name: "launch",
        description: "Start a program inside the session (shell command), e.g. \"chromium https://example.com\".",
        params: || json!({ "command": { "type": "string" } }),
    },
    Action { name: "windows", description: "List the session's windows: app id, title, focus, visibility, geometry in screenshot pixels.", params: none },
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
            std::thread::sleep(std::time::Duration::from_secs_f64(secs));
            Ok(json!({ "success": true }))
        }
        "hold_key" => {
            let text = params["text"].as_str().ok_or("hold_key needs text")?;
            let secs = params["duration"].as_f64().unwrap_or(1.0).clamp(0.0, 60.0);
            let down = crate::session::to_session(session, json!({ "action": "key_down", "text": text }))?;
            if down["success"] != true {
                return Ok(down);
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(secs));
            crate::session::to_session(session, json!({ "action": "key_up", "text": text }))
        }
        "type" => {
            let text: Vec<char> = params["text"].as_str().ok_or("type needs text")?.chars().collect();
            let mut typed = 0;
            for piece in text.chunks(PIECE) {
                if typed > 0 {
                    std::thread::sleep(PIECE_PAUSE);
                }
                let request = json!({ "action": "type", "text": piece.iter().collect::<String>() });
                let mut reply = crate::session::to_session(session, request)?;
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
        "screenshot" | "zoom" => {
            // Give apps a moment to redraw after the previous action, so the image shows its result.
            std::thread::sleep(std::time::Duration::from_millis(SETTLE_MS));
            request["action"] = json!(name);
            crate::session::to_session(session, request)
        }
        _ => {
            request["action"] = json!(name);
            crate::session::to_session(session, request)
        }
    }
}
