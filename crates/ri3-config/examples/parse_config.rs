//! Prints the parser trace for a config read from stdin: `./dev cargo run --example parse_config < config`.

use std::io::Read;

use ri3_config::ConfigEvent;
use ri3_config::preprocess::{Variables, preprocess};

fn main() {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw).unwrap();
    let pre = preprocess(&raw, &mut Variables::default());
    let mut errors = 0;
    for event in ri3_config::parse_config(&pre.text, "<stdin>") {
        match event {
            ConfigEvent::Call(c) if c.func.starts_with("cfg_criteria_init") => {}
            ConfigEvent::Call(c) => println!("{c}"),
            ConfigEvent::Error(e) => {
                errors += 1;
                for line in e.report {
                    eprintln!("ERROR: {line}");
                }
            }
        }
    }
    eprintln!("{errors} error(s), invalid sets: {}", pre.invalid_sets);
}
