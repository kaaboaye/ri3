//! The parser runtime: walks the input through the states of a [`Spec`] and emits the `call` actions it hits.
//!
//! This follows `i3/src/config_parser.c` and `i3/src/commands_parser.c` closely, quirks included, because
//! configs in the wild depend on exactly how i3 tokenizes them.

use std::fmt;
use std::sync::OnceLock;

use crate::spec::{ArgSpec, Matcher, Next, Spec, Token};

pub fn config_spec() -> &'static Spec {
    static SPEC: OnceLock<Spec> = OnceLock::new();
    SPEC.get_or_init(|| Spec::parse(include_str!("../specs/config.spec")))
}

pub fn commands_spec() -> &'static Spec {
    static SPEC: OnceLock<Spec> = OnceLock::new();
    SPEC.get_or_init(|| Spec::parse(include_str!("../specs/commands.spec")))
}

/// A value passed to a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Str(Option<String>),
    Long(i64),
    State(usize),
    Int(i64),
    Literal(String),
    Null,
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => s.as_deref(),
            Value::Literal(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_long(&self) -> i64 {
        match self {
            Value::Long(n) | Value::Int(n) => *n,
            Value::State(n) => *n as i64,
            _ => 0,
        }
    }
}

/// One `call` action reached by the parser, e.g. `cmd_focus(0)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub func: &'static str,
    pub args: Vec<Value>,
}

impl Call {
    pub fn arg(&self, i: usize) -> &Value {
        &self.args[i]
    }

    pub fn str(&self, i: usize) -> Option<&str> {
        self.args[i].as_str()
    }

    pub fn long(&self, i: usize) -> i64 {
        self.args[i].as_long()
    }
}

/// Formats like i3's test parser binaries, e.g. `cmd_move_con_to_output(NULL, 1)`.
impl fmt::Display for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}(", self.func)?;
        for (i, arg) in self.args.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            match arg {
                Value::Str(Some(s)) | Value::Literal(s) => f.write_str(s)?,
                Value::Str(None) => f.write_str("(null)")?,
                Value::Long(n) | Value::Int(n) => write!(f, "{n}")?,
                Value::State(n) => write!(f, "{n}")?,
                Value::Null => f.write_str("NULL")?,
            }
        }
        f.write_str(")")
    }
}

/// A config syntax error, with the report i3 logs for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub message: String,
    pub line: usize,
    /// The lines i3 logs, each prefixed with `CONFIG: `.
    pub report: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigEvent {
    Call(Call),
    Error(ConfigError),
}

/// A command syntax error, with the fields of i3's JSON error reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    pub message: String,
    pub input: String,
    /// Same length as `input`, with `^` under the part that failed to parse.
    pub position: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandParse {
    /// The calls in order. Calls before a syntax error are kept: i3 runs them too.
    pub calls: Vec<Call>,
    pub error: Option<CommandError>,
}

/// The identifier → value store of i3's parser (a fixed stack of 10 entries in C).
#[derive(Default)]
struct Stack {
    entries: Vec<(&'static str, StackValue)>,
}

enum StackValue {
    Str(String),
    Long(i64),
}

impl Stack {
    fn push_str(&mut self, identifier: &'static str, s: &str) {
        // Repeated identifiers (e.g. several modifiers) are joined with commas.
        for (id, value) in &mut self.entries {
            if *id == identifier {
                if let StackValue::Str(prev) = value {
                    prev.push(',');
                    prev.push_str(s);
                }
                return;
            }
        }
        self.entries.push((identifier, StackValue::Str(s.to_string())));
    }

    fn push_long(&mut self, identifier: &'static str, n: i64) {
        self.entries.push((identifier, StackValue::Long(n)));
    }

    fn get_str(&self, identifier: &str) -> Option<String> {
        self.entries.iter().find(|(id, _)| *id == identifier).map(|(_, v)| match v {
            StackValue::Str(s) => s.clone(),
            StackValue::Long(n) => n.to_string(),
        })
    }

    fn get_long(&self, identifier: &str) -> i64 {
        match self.entries.iter().find(|(id, _)| *id == identifier) {
            Some((_, StackValue::Long(n))) => *n,
            _ => 0,
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Byte access that returns 0 past the end, like reading a C string up to its terminator.
struct Input<'a> {
    bytes: &'a [u8],
}

impl Input<'_> {
    fn at(&self, i: isize) -> u8 {
        if i < 0 { 0 } else { self.bytes.get(i as usize).copied().unwrap_or(0) }
    }

    fn len(&self) -> isize {
        self.bytes.len() as isize
    }

    fn matches_literal(&self, walk: isize, lit: &str) -> bool {
        let lit = lit.as_bytes();
        let start = walk as usize;
        start + lit.len() <= self.bytes.len() && self.bytes[start..start + lit.len()].eq_ignore_ascii_case(lit)
    }

    /// `strtol(walk, &end, 10)`; `None` when no number was found or it overflowed.
    fn strtol(&self, walk: isize) -> Option<(i64, isize)> {
        let mut i = walk;
        while matches!(self.at(i), b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
            i += 1;
        }
        let negative = match self.at(i) {
            b'-' => {
                i += 1;
                true
            }
            b'+' => {
                i += 1;
                false
            }
            _ => false,
        };
        let digits_start = i;
        let mut value: i64 = 0;
        let mut overflow = false;
        while self.at(i).is_ascii_digit() {
            let d = (self.at(i) - b'0') as i64;
            value = match value.checked_mul(10).and_then(|v| if negative { v.checked_sub(d) } else { v.checked_add(d) }) {
                Some(v) => v,
                None => {
                    overflow = true;
                    value
                }
            };
            i += 1;
        }
        if i == digits_start || overflow { None } else { Some((value, i)) }
    }

    fn string(&self, from: isize, to: isize, unescape_backslash: bool) -> String {
        let mut out = Vec::with_capacity((to - from).max(0) as usize);
        let mut i = from;
        while i < to {
            if self.at(i) == b'\\' && (self.at(i + 1) == b'"' || (unescape_backslash && self.at(i + 1) == b'\\')) {
                i += 1;
            }
            out.push(self.at(i));
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn start_of_line(&self, mut walk: isize) -> isize {
        while walk >= 0 && self.at(walk) != b'\n' && self.at(walk) != b'\r' {
            walk -= 1;
        }
        walk + 1
    }

    fn single_line(&self, start: isize) -> String {
        let start = start.max(0) as usize;
        let rest = &self.bytes[start.min(self.bytes.len())..];
        let end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
        String::from_utf8_lossy(&rest[..end]).into_owned()
    }
}

/// Input as C sees it: everything up to the first NUL byte.
fn c_string(input: &str) -> &[u8] {
    let bytes = input.as_bytes();
    &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
}

fn make_call(spec: &'static Spec, index: usize, stack: &Stack) -> Call {
    let call = &spec.calls[index];
    let args = call
        .args
        .iter()
        .map(|arg| match arg {
            ArgSpec::Str(name) => Value::Str(stack.get_str(name)),
            ArgSpec::Long(name) => Value::Long(stack.get_long(name)),
            ArgSpec::State(s) => Value::State(*s),
            ArgSpec::Int(n) => Value::Int(*n),
            ArgSpec::Literal(s) => Value::Literal(s.clone()),
            ArgSpec::Null => Value::Null,
        })
        .collect();
    Call { func: call.func.as_str(), args }
}

fn expected_tokens(tokens: &[Token], skip_error: bool) -> String {
    let mut out = String::from("Expected one of these tokens: ");
    for (c, token) in tokens.iter().enumerate() {
        match &token.matcher {
            Matcher::Literal(lit) => {
                out.push('\'');
                out.push_str(lit);
                out.push('\'');
            }
            Matcher::Error if skip_error => continue,
            other => {
                out.push('<');
                out.push_str(match other {
                    Matcher::Number => "number",
                    Matcher::Word => "word",
                    Matcher::String => "string",
                    Matcher::Line => "line",
                    Matcher::End => "end",
                    Matcher::Error => "error",
                    Matcher::Literal(_) => unreachable!(),
                });
                out.push('>');
            }
        }
        if c + 1 < tokens.len() {
            out.push_str(", ");
        }
    }
    out
}

fn identifier(token: &'static Token) -> Option<&'static str> {
    token.identifier.as_deref()
}

/// Parses config text (variables already substituted). `filename` only appears in error reports.
pub fn parse_config(input: &str, filename: &str) -> Vec<ConfigEvent> {
    parse_config_located(input, filename).into_iter().map(|(_, event)| event).collect()
}

/// Like [`parse_config`], with the 1-based line each event comes from (counted like i3 does for its error
/// reports, i.e. in the preprocessed text where continuation lines are already joined).
pub fn parse_config_located(input: &str, filename: &str) -> Vec<(usize, ConfigEvent)> {
    let spec = config_spec();
    let input = Input { bytes: c_string(input) };
    let len = input.len();
    let initial = spec.initial;

    let mut events = Vec::new();
    let mut state = initial;
    let mut statelist = vec![initial];
    let mut stack = Stack::default();
    let mut criteria_next_state = initial;
    let mut linecnt: usize = 1;

    let criteria_init = |events: &mut Vec<(usize, ConfigEvent)>, line: usize| {
        events.push((line, ConfigEvent::Call(Call { func: "cfg_criteria_init", args: vec![Value::State(initial)] })));
    };
    criteria_init(&mut events, linecnt);

    // Moves to the token's next state, running its call if it has one.
    let next_state = |token: &Token,
                      state: &mut usize,
                      statelist: &mut Vec<usize>,
                      stack: &mut Stack,
                      criteria_next_state: &mut usize,
                      events: &mut Vec<(usize, ConfigEvent)>,
                      line: usize| {
        let next = match token.next {
            Next::State(s) => s,
            Next::Call(index) => {
                let call = make_call(spec, index, stack);
                let mut next = spec.calls[index].next;
                match call.func {
                    "cfg_criteria_init" => *criteria_next_state = call.long(0) as usize,
                    "cfg_criteria_pop_state" => next = *criteria_next_state,
                    _ => {}
                }
                events.push((line, ConfigEvent::Call(call)));
                stack.clear();
                next
            }
        };
        *state = next;
        if next == initial {
            stack.clear();
        }
        match statelist.iter().position(|&s| s == next) {
            Some(i) => statelist.truncate(i + 1),
            None => statelist.push(next),
        }
    };

    let mut walk: isize = 0;
    while walk <= len {
        while input.at(walk) == b' ' || input.at(walk) == b'\t' {
            walk += 1;
        }

        let tokens = &spec.tokens[state];
        let mut handled = false;
        for token in tokens {
            match &token.matcher {
                Matcher::Literal(lit) => {
                    if input.matches_literal(walk, lit) {
                        if let Some(id) = identifier(token) {
                            stack.push_str(id, lit);
                        }
                        walk += lit.len() as isize;
                        next_state(token, &mut state, &mut statelist, &mut stack, &mut criteria_next_state, &mut events, linecnt);
                        handled = true;
                        break;
                    }
                }
                Matcher::Number => {
                    if let Some((num, end)) = input.strtol(walk) {
                        if let Some(id) = identifier(token) {
                            stack.push_long(id, num);
                        }
                        walk = end;
                        next_state(token, &mut state, &mut statelist, &mut stack, &mut criteria_next_state, &mut events, linecnt);
                        handled = true;
                        break;
                    }
                }
                Matcher::String | Matcher::Word => {
                    let mut beginning = walk;
                    if input.at(walk) == b'"' {
                        beginning += 1;
                        walk += 1;
                        while input.at(walk) != 0 && (input.at(walk) != b'"' || input.at(walk - 1) == b'\\') {
                            walk += 1;
                        }
                    } else if token.matcher == Matcher::String {
                        while !matches!(input.at(walk), 0 | b'\r' | b'\n') {
                            walk += 1;
                        }
                    } else {
                        while !matches!(input.at(walk), b' ' | b'\t' | b']' | b',' | b';' | b'\r' | b'\n' | 0) {
                            walk += 1;
                        }
                    }
                    if walk != beginning {
                        let s = input.string(beginning, walk, false);
                        if let Some(id) = identifier(token) {
                            stack.push_str(id, &s);
                        }
                        if input.at(walk) == b'"' {
                            walk += 1;
                        }
                        next_state(token, &mut state, &mut statelist, &mut stack, &mut criteria_next_state, &mut events, linecnt);
                        handled = true;
                        break;
                    }
                }
                Matcher::Line => {
                    while !matches!(input.at(walk), 0 | b'\n' | b'\r') {
                        walk += 1;
                    }
                    next_state(token, &mut state, &mut statelist, &mut stack, &mut criteria_next_state, &mut events, linecnt);
                    handled = true;
                    linecnt += 1;
                    walk += 1;
                    break;
                }
                Matcher::End => {
                    if matches!(input.at(walk), 0 | b'\n' | b'\r') {
                        next_state(token, &mut state, &mut statelist, &mut stack, &mut criteria_next_state, &mut events, linecnt);
                        handled = true;
                        criteria_init(&mut events, linecnt);
                        linecnt += 1;
                        walk += 1;
                        break;
                    }
                }
                Matcher::Error => {}
            }
        }

        if handled {
            continue;
        }

        let message = expected_tokens(tokens, true);
        let error_line = input.start_of_line(walk);
        let mut position = String::new();
        let mut copywalk = error_line;
        while !matches!(input.at(copywalk), b'\n' | b'\r' | 0) {
            position.push(if copywalk >= walk {
                '^'
            } else if input.at(copywalk) == b'\t' {
                '\t'
            } else {
                ' '
            });
            copywalk += 1;
        }

        let mut report = vec![format!("CONFIG: {message}"), format!("CONFIG: (in file {filename})")];
        if linecnt > 1 {
            let p1 = input.start_of_line(error_line - 2);
            if linecnt > 2 {
                let p2 = input.start_of_line(p1 - 2);
                report.push(format!("CONFIG: Line {:>3}: {}", linecnt - 2, input.single_line(p2)));
            }
            report.push(format!("CONFIG: Line {:>3}: {}", linecnt - 1, input.single_line(p1)));
        }
        report.push(format!("CONFIG: Line {:>3}: {}", linecnt, input.single_line(error_line)));
        report.push(format!("CONFIG:           {position}"));
        let mut after = error_line;
        for i in 0..2 {
            let rest = &input.bytes[(after.max(0) as usize).min(input.bytes.len())..];
            if let Some(nl) = rest.iter().position(|&b| b == b'\n')
                && input.at(after + nl as isize + 1) != 0
            {
                after += nl as isize + 1;
                report.push(format!("CONFIG: Line {:>3}: {}", linecnt + i + 1, input.single_line(after)));
            }
        }
        events.push((linecnt, ConfigEvent::Error(ConfigError { message, line: linecnt, report })));

        // Skip the rest of this line and continue in the nearest state that has an <error> token.
        while walk <= len && input.at(walk) != b'\n' {
            walk += 1;
        }
        stack.clear();
        let recovery = statelist
            .iter()
            .rev()
            .find_map(|&s| spec.tokens[s].iter().find(|t| t.matcher == Matcher::Error))
            .expect("config spec has no <error> token to recover with");
        next_state(recovery, &mut state, &mut statelist, &mut stack, &mut criteria_next_state, &mut events, linecnt);
    }

    events
}

/// Parses a command string, as sent over IPC or bound to a key.
pub fn parse_command(input: &str) -> CommandParse {
    let spec = commands_spec();
    let original = input;
    let input = Input { bytes: c_string(input) };
    let len = input.len();
    let initial = spec.initial;

    let mut result = CommandParse::default();
    let mut state = initial;
    let mut stack = Stack::default();
    result.calls.push(Call { func: "cmd_criteria_init", args: vec![] });

    let next_state = |token: &Token, state: &mut usize, stack: &mut Stack, calls: &mut Vec<Call>| match token.next {
        Next::Call(index) => {
            calls.push(make_call(spec, index, stack));
            *state = spec.calls[index].next;
            stack.clear();
        }
        Next::State(s) => {
            *state = s;
            if s == initial {
                stack.clear();
            }
        }
    };

    let mut walk: isize = 0;
    while walk <= len {
        while matches!(input.at(walk), b' ' | b'\t' | b'\r' | b'\n') {
            walk += 1;
        }

        let tokens = &spec.tokens[state];
        let mut handled = false;
        for token in tokens {
            match &token.matcher {
                Matcher::Literal(lit) => {
                    if input.matches_literal(walk, lit) {
                        if let Some(id) = identifier(token) {
                            stack.push_str(id, lit);
                        }
                        walk += lit.len() as isize;
                        next_state(token, &mut state, &mut stack, &mut result.calls);
                        handled = true;
                        break;
                    }
                }
                Matcher::Number => {
                    if let Some((num, end)) = input.strtol(walk) {
                        if let Some(id) = identifier(token) {
                            stack.push_long(id, num);
                        }
                        walk = end;
                        next_state(token, &mut state, &mut stack, &mut result.calls);
                        handled = true;
                        break;
                    }
                }
                Matcher::String | Matcher::Word => {
                    let as_word = token.matcher == Matcher::Word;
                    let mut beginning = walk;
                    if input.at(walk) == b'"' {
                        beginning += 1;
                        walk += 1;
                        while input.at(walk) != 0 && input.at(walk) != b'"' {
                            if input.at(walk) == b'\\' && input.at(walk + 1) != 0 {
                                walk += 1;
                            }
                            walk += 1;
                        }
                    } else if !as_word {
                        while !matches!(input.at(walk), b';' | b',' | 0 | b'\r' | b'\n') {
                            walk += 1;
                        }
                    } else {
                        while !matches!(input.at(walk), b' ' | b'\t' | b']' | b',' | b';' | b'\r' | b'\n' | 0) {
                            walk += 1;
                        }
                    }
                    if walk != beginning {
                        let s = input.string(beginning, walk, true);
                        if let Some(id) = identifier(token) {
                            stack.push_str(id, &s);
                        }
                        if input.at(walk) == b'"' {
                            walk += 1;
                        }
                        next_state(token, &mut state, &mut stack, &mut result.calls);
                        handled = true;
                        break;
                    }
                }
                Matcher::End => {
                    let c = input.at(walk);
                    if matches!(c, 0 | b',' | b';') {
                        next_state(token, &mut state, &mut stack, &mut result.calls);
                        handled = true;
                        if c == 0 || c == b';' {
                            result.calls.push(Call { func: "cmd_criteria_init", args: vec![] });
                        }
                        walk += 1;
                        break;
                    }
                }
                Matcher::Line | Matcher::Error => {}
            }
        }

        if !handled {
            let message = expected_tokens(tokens, false);
            let position: String = (0..len).map(|i| if i >= walk { '^' } else { ' ' }).collect();
            result.error = Some(CommandError { message, input: original.to_string(), position });
            break;
        }
    }

    result
}
