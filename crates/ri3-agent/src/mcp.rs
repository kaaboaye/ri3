//! A minimal MCP server (JSON-RPC 2.0 over stdio, newline-delimited) exposing the same actions as tools.
//! Screenshots come back as image content, so harnesses that show MCP images skip the file round trip.

use std::io::{BufRead, Write};
use std::process::ExitCode;

use serde_json::{Value, json};

use crate::actions::{ACTIONS, find, run};
use crate::session;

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

fn text_result(value: &Value, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": value.to_string() }], "isError": is_error })
}

fn call(name: &str, args: &Value, current: &mut Option<String>) -> Value {
    match name {
        "session_start" => {
            let Some(session_name) = args["name"].as_str() else {
                return text_result(&json!("session_start needs name"), true);
            };
            match session::start(session_name) {
                Ok(reply) => {
                    let ok = reply["success"] == true;
                    if ok {
                        *current = Some(session_name.to_string());
                    }
                    text_result(&reply, !ok)
                }
                Err(e) => text_result(&json!(e), true),
            }
        }
        "session_stop" => {
            let Some(session_name) = args["name"].as_str() else {
                return text_result(&json!("session_stop needs name"), true);
            };
            current.take_if(|current| current == session_name);
            match session::stop(session_name) {
                Ok(r) => text_result(&r, r["success"] != true),
                Err(e) => text_result(&json!(e), true),
            }
        }
        "session_list" => match session::to_main(json!({ "action": "session_list" })) {
            Ok(r) => text_result(&r, false),
            Err(e) => text_result(&json!(e), true),
        },
        _ if find(name).is_some() => {
            let session = args["session"].as_str().map(String::from).or_else(|| current.clone());
            let Some(session) = session else {
                return text_result(&json!("no session: call session_start first"), true);
            };
            let mut params = args.clone();
            if let Some(obj) = params.as_object_mut() {
                obj.remove("session");
            }
            match run(&session, name, &params) {
                Ok(reply) if reply["success"] == true && reply.get("png").is_some() => json!({
                    "content": [
                        { "type": "image", "data": reply["png"], "mimeType": "image/png" },
                        { "type": "text", "text": format!("{}x{} screenshot", reply["width"], reply["height"]) },
                    ],
                    "isError": false,
                }),
                Ok(reply) => text_result(&reply, reply["success"] != true),
                Err(e) if e.starts_with("no agent session") => {
                    text_result(&json!(format!("{e}; start it with the session_start tool")), true)
                }
                Err(e) => text_result(&json!(e), true),
            }
        }
        _ => text_result(&json!(format!("unknown tool {name}")), true),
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
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            let err = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } });
            let _ = writeln!(stdout, "{err}");
            continue;
        };
        let id = request.get("id").cloned();
        let method = request["method"].as_str().unwrap_or("");
        let result = match method {
            "initialize" => Some(Ok(json!({
                "protocolVersion": request["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "ri3-agent", "version": env!("CARGO_PKG_VERSION") },
                "instructions": format!(
                    "Computer use in a ri3 agent session, a desktop of your own (1280x800) that the user sees as a window. \
                     Start with session_start, then take a screenshot; coordinates are pixels of the screenshot. An action \
                     that fails with user_in_control did nothing: the user is working in the session, so wait and try \
                     again.{}",
                    ri3_ipc::guide_hint()
                ),
            }))),
            "ping" => Some(Ok(json!({}))),
            "tools/list" => Some(Ok(json!({ "tools": tools() }))),
            "tools/call" => {
                let name = request["params"]["name"].as_str().unwrap_or("");
                let args = request["params"].get("arguments").cloned().unwrap_or(json!({}));
                Some(Ok(call(name, &args, &mut current)))
            }
            _ if id.is_none() => None, // notifications
            _ => Some(Err(json!({ "code": -32601, "message": format!("unknown method {method}") }))),
        };
        if let (Some(id), Some(result)) = (id, result) {
            let response = match result {
                Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
                Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
            };
            if writeln!(stdout, "{response}").and_then(|_| stdout.flush()).is_err() {
                break;
            }
        }
    }
    ExitCode::SUCCESS
}
