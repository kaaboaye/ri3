//! `ri3-agent`: Computer Use for AI agents. Early version: screenshots only.
//!
//!     ri3-agent screenshot [-o FILE.png] [--output NAME]

use std::process::ExitCode;

use base64::Engine;
use ri3_ipc::MessageType;
use ri3_ipc::client::Client;

fn usage() -> ExitCode {
    eprintln!("usage: ri3-agent screenshot [-o FILE.png] [--output NAME]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(action) = args.first() else { return usage() };
    match action.as_str() {
        "screenshot" => {
            let mut file = "screenshot.png".to_string();
            let mut output = None;
            let mut rest = args[1..].iter();
            while let Some(arg) = rest.next() {
                match arg.as_str() {
                    "-o" => file = rest.next().cloned().unwrap_or(file),
                    "--output" => output = rest.next().cloned(),
                    _ => return usage(),
                }
            }
            let request = serde_json::json!({ "action": "screenshot", "output": output });
            let reply = match Client::connect_env().and_then(|mut c| {
                c.request_json::<serde_json::Value>(MessageType::Ri3Agent, request.to_string().as_bytes())
            }) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("ri3-agent: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if reply["success"] != true {
                eprintln!("ri3-agent: {}", reply["error"].as_str().unwrap_or("failed"));
                return ExitCode::FAILURE;
            }
            let png = base64::engine::general_purpose::STANDARD.decode(reply["png"].as_str().unwrap_or("")).unwrap();
            if let Err(err) = std::fs::write(&file, png) {
                eprintln!("ri3-agent: {file}: {err}");
                return ExitCode::FAILURE;
            }
            println!("{}", serde_json::json!({ "file": file, "width": reply["width"], "height": reply["height"] }));
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
