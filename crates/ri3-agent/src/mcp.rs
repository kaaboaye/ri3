//! A minimal MCP server (JSON-RPC 2.0 over stdio, newline-delimited) exposing the same actions as tools.
//! Screenshots come back as image content, so harnesses that show MCP images skip the file round trip.

use std::io::{BufRead, Write};
use std::process::ExitCode;

use serde_json::{Value, json};

use crate::actions::{ACTIONS, find, run};
use crate::session::{self, Failure};

const PROTOCOL_VERSION: &str = "2025-06-18";

fn session_param() -> Value {
    json!({ "type": "string", "description": "agent session name; defaults to the session given at startup or the last one started" })
}

fn tools() -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "session_start",
            "description": "Start (or reuse) an agent session: a desktop of your own (1280x800), shown to the user as a window. \
                            Nothing in it disturbs them. Do this first.",
            "inputSchema": { "type": "object", "properties": { "name": { "type": "string", "description": "short name, e.g. \"upload-invoices\"" } }, "required": ["name"] },
        }),
        json!({
            "name": "session_stop",
            "description": "Stop an agent session: closes its windows, then ends what is left. Returns once it is gone.",
            "inputSchema": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
        }),
        json!({
            "name": "session_list",
            "description": "List running agent sessions, with the workspace of the user's that shows them.",
            "inputSchema": { "type": "object", "properties": {} },
        }),
    ];
    for action in ACTIONS {
        let mut properties = (action.params)();
        properties["session"] = session_param();
        tools.push(json!({
            "name": action.name,
            "description": action.description,
            "inputSchema": { "type": "object", "properties": properties, "required": action.required },
        }));
    }
    tools
}

/// A tool's result: the reply as structured content and as text, with its image if it has one.
fn result(mut reply: Value) -> Value {
    let is_error = reply["success"] != true;
    let png = reply.as_object_mut().and_then(|reply| reply.remove("png"));
    let mut content: Vec<Value> = png.map(|png| json!({ "type": "image", "data": png, "mimeType": "image/png" })).into_iter().collect();
    content.push(json!({ "type": "text", "text": reply.to_string() }));
    json!({ "content": content, "structuredContent": reply, "isError": is_error })
}

fn failure(failure: Failure) -> Value {
    result(failure.reply())
}

/// A session is missing: the tool to start one is right there.
fn hint(mut failure: Failure) -> Failure {
    if failure.code == "no_session" {
        failure.message.push_str("; start it with the session_start tool");
    }
    failure
}

/// A tool's result with how long it took, from the call to the reply (`elapsed_ms`, to a hundredth).
fn timed_call(name: &str, args: &Value, current: &mut Option<String>) -> Value {
    let started = std::time::Instant::now();
    let mut result = call(name, args, current);
    let elapsed = json!(crate::actions::millis(started.elapsed()));
    if let Some(reply) = result.get_mut("structuredContent").and_then(Value::as_object_mut) {
        reply.insert("elapsed_ms".into(), elapsed);
        let text = Value::Object(reply.clone()).to_string();
        if let Some(content) = result["content"].as_array_mut().and_then(|c| c.last_mut()) {
            content["text"] = json!(text);
        }
    }
    result
}

fn call(name: &str, args: &Value, current: &mut Option<String>) -> Value {
    match name {
        "session_start" => {
            let Some(session_name) = args["name"].as_str() else {
                return failure(Failure::from("session_start needs name"));
            };
            match session::start(session_name) {
                Ok(reply) => {
                    if reply["success"] == true {
                        *current = Some(session_name.to_string());
                    }
                    result(reply)
                }
                Err(e) => failure(e),
            }
        }
        "session_stop" => {
            let Some(session_name) = args["name"].as_str() else {
                return failure(Failure::from("session_stop needs name"));
            };
            current.take_if(|current| current == session_name);
            session::stop(session_name).map_or_else(failure, result)
        }
        "session_list" => session::to_main(json!({ "action": "session_list" })).map_or_else(failure, result),
        _ if find(name).is_some() => {
            let session = args["session"].as_str().map(String::from).or_else(|| current.clone());
            let Some(session) = session else {
                return failure(Failure::new("no_session", "no session: call session_start first"));
            };
            let mut params = args.clone();
            if let Some(obj) = params.as_object_mut() {
                obj.remove("session");
            }
            run(&session, name, &params).map_err(hint).map_or_else(failure, result)
        }
        _ => failure(Failure::new("unknown_action", format!("unknown tool {name}"))),
    }
}

pub fn serve(mut current: Option<String>) -> ExitCode {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        crate::timings::begin();
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            let err = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } });
            let _ = writeln!(stdout, "{err}");
            continue;
        };
        crate::timings::parsed();
        let id = request.get("id").cloned();
        let method = request["method"].as_str().unwrap_or("");
        let mut called_tool: Option<String> = None;
        let result = match method {
            "initialize" => Some(Ok(json!({
                "protocolVersion": request["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "ri3-agent", "version": env!("CARGO_PKG_VERSION") },
                "instructions": format!(
                    "Computer use in a ri3 agent session, a desktop of your own (1280x800) that the user sees as a window. \
                     Start with session_start, then take a screenshot, or use elements (AT-SPI accessibility tree; \
                     document: true for only the web page, in every tool that takes an element); click_element, \
                     focus_element, set_text, select_option (dropdowns) and scroll_into_view act on UI elements by id, \
                     role or name, and wait_for_element \
                     (absent: true for gone), wait_for_value and wait_for_state (checked, enabled, expanded …) wait for \
                     them deterministically. Action coordinates are always in full 1280x800 pixels (even if screenshot \
                     scale < 1). For speed, group multi-step sequences into one batch call with screenshot: true (or \
                     zoom) at the end instead of making separate calls (each separate MCP call pays a full harness round \
                     trip; every reply says how long it took in elapsed_ms, a batch with timings: true also each step, \
                     with timings: \"summary\" sums by action and the slowest steps); \
                     its results are compact (no plain successes of input actions) unless compact: false, and a \
                     step with optional: true that fails with not_found or timeout is skipped, and one with if: \
                     {{element|absent|window: {{…}}, timeout}} runs only when that holds (else skipped with reason \
                     condition_false, or tree_incomplete where the accessibility tree was too large to tell; give a role: in a \
                     browser all elements of a role are searched at once, quickly and in full). All batch options and \
                     actions are validated upfront before anything runs. By default, if the window that received previous input in a batch \
                     disappears (closes or crashes), the batch stops with window_gone (plus a screenshot) so nothing \
                     leaks into another window, while clean closure of a dialog or same-process child window and normal \
                     focus switches to another existing or newly opened window continue into the new window; pass \
                     target_window_id to strictly pin the whole batch (keyboard focus and pointer coordinates) to one \
                     window (failing with focus_changed if focus or pointer targets move elsewhere; add allow_dialogs: \
                     true to permit its dialogs, those transient for it, not those of another window of the app; \
                     accessibility actions then go to whichever has the focus). \
                     Use wait_for_window, expect_focus (supports window_id, title, app_id), \
                     wait_for_change (always with a region), wait_for_idle, wait_for_element, wait_for_value and wait_for_state inside \
                     the batch. focus_element and set_text succeed only once the focus is on the element, and fail with \
                     disabled, not_focusable or focus_unconfirmed without a key sent; set_text then checks the field \
                     shows exactly the text (else text_unconfirmed). Input goes at the pace of the app, \
                     typing right after a shortcut into a browser (Ctrl+L) waits until it acted on it, and Return right \
                     after typing waits until a dialog is ready for it, and in a browser until its text field shows \
                     exactly what it had with the text in place of its selection, or what set_text set (else \
                     text_unconfirmed, no Return: a field that dropped a character, like 1234 for 12,34, maxlength, a \
                     page that stops keys); verify: \"formatted\" on type or set_text lets a field format it (a phone \
                     number: spaces, brackets, separators added, nothing dropped), verify: false skips it, and set_text \
                     and what pressed Return say verified: exact, formatted, contains, unreadable or skipped. Screenshots report input_acked, settled, settle_reason (only when unsettled) and waited_ms; \
                     settled: true only with confidence: typed text is checked in the browser field, and other keys \
                     into a browser, whose renderer may still be busy with them, count as taken 5 ms a key later: the \
                     picture (and wait_for_idle) waits for that up to 2 s, once for the same keys, else says \
                     renderer_unconfirmed. A wait for \
                     the result of the last key that was not so when it began (wait_for_value equals/length, \
                     wait_for_state, wait_for_element) confirms it; with confirm_renderer: true any wait says it holds \
                     the final result. \
                     Errors have a code in structuredContent: user_in_control means the user is working in the session \
                     and nothing was done, so call wait_for_control and take a new screenshot. To type a secret, focus \
                     the field and give type from_command (e.g. op read) with where it may go: expect_domain (and \
                     expect_password) for a website, expect_window for another app. You never see it, and it is refused \
                     if the target does not match. Afterwards screenshots cover (redacted) the window of a page that may \
                     show it, elements/wait_for_element/wait_for_value refuse it with secret_protected, and its title \
                     is hidden (null in windows; wait_for_window and expect_focus match it by title only then) until \
                     the browser shows another page.{}",
                    ri3_ipc::guide_hint()
                ),
            }))),
            "ping" => Some(Ok(json!({}))),
            "tools/list" => Some(Ok(json!({ "tools": tools() }))),
            "tools/call" => {
                let name = request["params"]["name"].as_str().unwrap_or("");
                let args = request["params"].get("arguments").cloned().unwrap_or(json!({}));
                called_tool = Some(name.to_string());
                Some(Ok(timed_call(name, &args, &mut current)))
            }
            _ if id.is_none() => None, // notifications
            _ => Some(Err(json!({ "code": -32601, "message": format!("unknown method {method}") }))),
        };
        if let (Some(id), Some(result)) = (id, result) {
            let send_started = crate::timings::enabled().then(std::time::Instant::now);
            let response = match result {
                Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
                Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
            };
            let mut out = serde_json::to_vec(&response).unwrap_or_default();
            out.push(b'\n');
            if stdout.write_all(&out).and_then(|_| stdout.flush()).is_err() {
                break;
            }
            if let (Some(tool), Some(started)) = (called_tool, send_started) {
                crate::timings::finish(&tool, started.elapsed());
            }
        }
    }
    ExitCode::SUCCESS
}
