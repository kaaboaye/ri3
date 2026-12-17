//! Loader for i3's parser specification files (`specs/*.spec`, copied from `i3/parser-specs`).
//!
//! i3 turns these files into C tables with `generate-command-parser.pl`. We read them at runtime instead,
//! following the same rules, so the accepted syntax and the error messages stay identical to i3.

use std::collections::HashMap;

/// What a token matches in the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Matcher {
    /// A literal, matched case-insensitively as a prefix of the remaining input.
    Literal(String),
    Number,
    Word,
    String,
    Line,
    End,
    /// Never matches; marks the state to return to after a config error.
    Error,
}

/// An argument of a `call` action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgSpec {
    /// `$name`: the string stored under `name`, if any.
    Str(String),
    /// `&name`: the number stored under `name`, 0 if none.
    Long(String),
    /// A state name, passed as its index.
    State(usize),
    Int(i64),
    /// A quoted string literal like `"output"`.
    Literal(String),
    /// The C `NULL` literal.
    Null,
}

#[derive(Debug, Clone)]
pub struct CallSpec {
    pub func: String,
    pub args: Vec<ArgSpec>,
    /// State to continue in after the call (`INITIAL` unless the action names one).
    pub next: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    State(usize),
    /// Index into [`Spec::calls`].
    Call(usize),
}

#[derive(Debug, Clone)]
pub struct Token {
    pub matcher: Matcher,
    pub identifier: Option<String>,
    pub next: Next,
}

#[derive(Debug)]
pub struct Spec {
    /// State names, numbered like i3 does (longest name first, then alphabetically).
    pub names: Vec<String>,
    pub tokens: Vec<Vec<Token>>,
    pub calls: Vec<CallSpec>,
    pub initial: usize,
}

impl Spec {
    pub fn parse(text: &str) -> Spec {
        // Join continuation lines (starting with "->") onto the previous line, drop comments and blanks.
        let mut lines: Vec<String> = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("->") && !lines.is_empty() {
                lines.last_mut().unwrap().push_str(line);
            } else {
                lines.push(line.to_string());
            }
        }

        struct RawToken {
            token: String,
            identifier: Option<String>,
            action: String,
        }
        let mut order: Vec<String> = Vec::new();
        let mut raw: HashMap<String, Vec<RawToken>> = HashMap::new();
        let mut current = String::new();
        for line in &lines {
            if let Some(name) = line.strip_prefix("state ").and_then(|l| l.strip_suffix(':')) {
                current = name.to_string();
                if !raw.contains_key(&current) {
                    order.push(current.clone());
                    raw.insert(current.clone(), Vec::new());
                }
                continue;
            }
            let arrow = line.find("->").unwrap_or_else(|| panic!("spec line without '->': {line}"));
            let (lhs, action) = (&line[..arrow], line[arrow + 2..].trim());
            let lhs = lhs.trim_start();
            let (identifier, tokens) = split_identifier(lhs);
            let action = if action.is_empty() { current.clone() } else { action.to_string() };
            for token in tokens.split(',') {
                raw.get_mut(&current).expect("token outside of a state").push(RawToken {
                    token: token.trim().to_string(),
                    identifier: identifier.clone(),
                    action: action.clone(),
                });
            }
        }

        let mut names = order.clone();
        names.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let index: HashMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
        let state = |name: &str| -> usize {
            *index.get(name).unwrap_or_else(|| panic!("unknown state {name} in spec"))
        };

        let mut calls = Vec::new();
        let mut tokens: Vec<Vec<Token>> = vec![Vec::new(); names.len()];
        for name in &names {
            for t in &raw[name] {
                let matcher = if let Some(lit) = t.token.strip_prefix('\'') {
                    Matcher::Literal(lit.strip_suffix('\'').unwrap_or(lit).to_string())
                } else {
                    match t.token.as_str() {
                        "number" => Matcher::Number,
                        "word" => Matcher::Word,
                        "string" => Matcher::String,
                        "line" => Matcher::Line,
                        "end" => Matcher::End,
                        "error" => Matcher::Error,
                        other => panic!("unknown token type {other} in spec"),
                    }
                };
                let next = if let Some(call) = t.action.strip_prefix("call ") {
                    let (call, next) = match call.rfind("; ") {
                        Some(i) if call[i + 2..].chars().all(|c| c.is_ascii_uppercase() || c == '_') => {
                            (&call[..i], state(&call[i + 2..]))
                        }
                        _ => (call, state("INITIAL")),
                    };
                    let open = call.find('(').expect("call without arguments");
                    let func = call[..open].trim().to_string();
                    let args_text = call[open + 1..].trim_end().strip_suffix(')').expect("call without ')'");
                    let args = args_text
                        .split(',')
                        .map(str::trim)
                        .filter(|a| !a.is_empty())
                        .map(|a| parse_arg(a, &state))
                        .collect();
                    calls.push(CallSpec { func, args, next });
                    Next::Call(calls.len() - 1)
                } else {
                    Next::State(state(&t.action))
                };
                tokens[index[name.as_str()]].push(Token { matcher, identifier: t.identifier.clone(), next });
            }
        }

        let initial = state("INITIAL");
        Spec { names, tokens, calls, initial }
    }

    pub fn state(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }
}

/// Splits `ident = tokens` into its parts; the identifier is optional.
fn split_identifier(lhs: &str) -> (Option<String>, &str) {
    let ident_len = lhs.bytes().take_while(|b| b.is_ascii_lowercase() || *b == b'_').count();
    if ident_len > 0 {
        let rest = lhs[ident_len..].trim_start();
        if let Some(rest) = rest.strip_prefix('=') {
            return (Some(lhs[..ident_len].to_string()), rest.trim_start());
        }
    }
    (None, lhs)
}

fn parse_arg(arg: &str, state: &impl Fn(&str) -> usize) -> ArgSpec {
    if let Some(name) = arg.strip_prefix('$') {
        ArgSpec::Str(name.to_string())
    } else if let Some(name) = arg.strip_prefix('&') {
        ArgSpec::Long(name.to_string())
    } else if arg == "NULL" {
        ArgSpec::Null
    } else if let Some(lit) = arg.strip_prefix('"').and_then(|a| a.strip_suffix('"')) {
        ArgSpec::Literal(lit.to_string())
    } else if let Ok(n) = arg.parse() {
        ArgSpec::Int(n)
    } else {
        ArgSpec::State(state(arg))
    }
}
