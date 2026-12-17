//! Runs the cases of i3's parser tests (`i3/testcases/t/187-commands-parser.t` and `201-config-parser.t`,
//! extracted into `fixtures/` by `fixtures/extract-i3-tests.pl`) against our parser, comparing the same
//! trace i3's test binaries print.

use ri3_config::{ConfigEvent, parse_command, parse_config};

struct Case {
    name: String,
    input: String,
    expected: String,
}

fn load(file: &str) -> Vec<Case> {
    let path = format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"));
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    json.as_array()
        .unwrap()
        .iter()
        .map(|c| Case {
            name: c["name"].as_str().unwrap().to_string(),
            input: c["input"].as_str().unwrap().to_string(),
            expected: c["expected"].as_str().unwrap().to_string(),
        })
        .collect()
}

/// What `test.commands_parser` prints, filtered like the Perl test does.
fn command_trace(input: &str) -> String {
    let parse = parse_command(input);
    let mut lines: Vec<String> = parse
        .calls
        .iter()
        .filter(|c| c.func != "cmd_criteria_init" && c.func != "cmd_criteria_match_windows")
        .map(ToString::to_string)
        .collect();
    if let Some(e) = parse.error {
        lines.push(format!("ERROR: {}", e.message));
        lines.push(format!("ERROR: Your command: {}", e.input));
        lines.push(format!("ERROR:               {}", e.position));
    }
    lines.join("\n")
}

/// What `test.config_parser` prints, filtered like the Perl test does.
fn config_trace(input: &str) -> String {
    let mut lines = Vec::new();
    for event in parse_config(input, "<stdin>") {
        match event {
            ConfigEvent::Call(c) if c.func == "cfg_criteria_init" || c.func == "cfg_criteria_pop_state" => {}
            ConfigEvent::Call(c) => lines.push(c.to_string()),
            ConfigEvent::Error(e) => lines.extend(e.report.iter().map(|l| format!("ERROR: {l}"))),
        }
    }
    lines.join("\n") + "\n"
}

fn run(file: &str, trace: fn(&str) -> String) {
    let cases = load(file);
    assert!(cases.len() > 20, "fixture {file} looks truncated");
    let mut failures = Vec::new();
    for case in &cases {
        let got = trace(&case.input);
        if got != case.expected {
            failures.push(format!(
                "--- {}\ninput:\n{}\nexpected:\n{}\ngot:\n{}\n",
                case.name, case.input, case.expected, got
            ));
        }
    }
    assert!(failures.is_empty(), "{} of {} cases failed:\n{}", failures.len(), cases.len(), failures.join("\n"));
}

#[test]
fn i3_commands_parser_cases() {
    run("i3-commands-parser.json", command_trace);
}

#[test]
fn i3_config_parser_cases() {
    run("i3-config-parser.json", config_trace);
}
