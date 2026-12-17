//! Loads a config and prints it with its errors and warnings:
//! `./dev cargo run --example load_config -- path/to/config`, or with the config on stdin
//! (`./dev cargo run --example load_config < config`, includes then resolve against the current directory).

use std::io::Read;

use ri3_config::Config;

fn main() {
    let result = match std::env::args_os().nth(1) {
        Some(path) => Config::load(path),
        None => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text).expect("cannot read stdin");
            Config::from_str(&text, "<stdin>")
        }
    };
    println!("{:#?}", result.config);
    for error in &result.errors {
        eprintln!("ERROR: {error}");
    }
    for warning in &result.warnings {
        eprintln!("WARNING: {warning}");
    }
    let config = &result.config;
    let bindings: usize = config.modes.iter().map(|mode| mode.bindings.len()).sum();
    eprintln!(
        "{} file(s) read, {} mode(s), {} binding(s), {} bar(s), {} error(s), {} warning(s)",
        result.files.len(),
        config.modes.len(),
        bindings,
        config.bars.len(),
        result.errors.len(),
        result.warnings.len()
    );
}
