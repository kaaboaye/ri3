//! The i3bar protocol (i3's `docs/i3bar-protocol`): what `status_command` prints, and the click events written
//! back to it. Ported from `i3bar/src/child.c` and `parse_json_header.c`.
//!
//! The first line decides the format: a JSON header with `"version": 1` or more means JSON, anything else is
//! plain text where every line replaces the status line. In JSON mode an endless array follows, each element an
//! array of blocks (one status line).

use serde::Serialize;
use serde_json::Value;

/// The JSON header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub version: i64,
    pub click_events: bool,
    pub stop_signal: i64,
    pub cont_signal: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// `min_width`: pixels, or the width a text would take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MinWidth {
    Pixels(u32),
    Text(String),
}

/// One block of the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub full_text: String,
    pub short_text: Option<String>,
    pub color: Option<String>,
    pub background: Option<String>,
    pub border: Option<String>,
    pub border_top: u32,
    pub border_right: u32,
    pub border_bottom: u32,
    pub border_left: u32,
    pub min_width: Option<MinWidth>,
    pub align: Align,
    pub urgent: bool,
    pub name: Option<String>,
    pub instance: Option<String>,
    /// Draw a separator after this block.
    pub separator: bool,
    /// `None` means i3bar's default: 9 px, or 8 px plus the width of the `separator_symbol`.
    pub separator_block_width: Option<u32>,
    /// `"markup": "pango"`: the texts are pango markup.
    pub markup: bool,
}

impl Block {
    /// A block showing `text` with default settings (plain text mode, error messages).
    pub fn text(text: &str) -> Block {
        Block {
            full_text: text.to_string(),
            short_text: None,
            color: None,
            background: None,
            border: None,
            border_top: 1,
            border_right: 1,
            border_bottom: 1,
            border_left: 1,
            min_width: None,
            align: Align::Left,
            urgent: false,
            name: None,
            instance: None,
            separator: true,
            separator_block_width: None,
            markup: false,
        }
    }

    /// A block from its JSON object. Like i3bar, keys are case-insensitive, unknown keys and values of the wrong
    /// type are ignored, and a missing `full_text` is shown as a spec violation.
    pub fn from_json(value: &Value) -> Block {
        let mut block = Block::text("SPEC VIOLATION: full_text is NULL!");
        let Some(map) = value.as_object() else { return block };
        let uint = |v: &Value| v.as_i64().map(|n| n.clamp(0, i64::from(u32::MAX)) as u32);
        for (key, v) in map {
            match key.to_ascii_lowercase().as_str() {
                "full_text" => {
                    if let Some(s) = v.as_str() {
                        block.full_text = s.to_string();
                    }
                }
                "short_text" => block.short_text = v.as_str().map(String::from),
                "color" => block.color = v.as_str().map(String::from),
                "background" => block.background = v.as_str().map(String::from),
                "border" => block.border = v.as_str().map(String::from),
                "border_top" => block.border_top = uint(v).unwrap_or(block.border_top),
                "border_right" => block.border_right = uint(v).unwrap_or(block.border_right),
                "border_bottom" => block.border_bottom = uint(v).unwrap_or(block.border_bottom),
                "border_left" => block.border_left = uint(v).unwrap_or(block.border_left),
                "min_width" => {
                    block.min_width = match v {
                        Value::String(s) => Some(MinWidth::Text(s.clone())),
                        _ => uint(v).map(MinWidth::Pixels),
                    }
                }
                "align" => {
                    block.align = match v.as_str() {
                        Some("center") => Align::Center,
                        Some("right") => Align::Right,
                        _ => Align::Left,
                    }
                }
                "urgent" => block.urgent = v.as_bool().unwrap_or(block.urgent),
                "separator" => block.separator = v.as_bool().unwrap_or(block.separator),
                "separator_block_width" => block.separator_block_width = uint(v).or(block.separator_block_width),
                "markup" => block.markup = v.as_str().is_some_and(|m| m.eq_ignore_ascii_case("pango")),
                "name" => block.name = v.as_str().map(String::from),
                "instance" => block.instance = v.as_str().map(String::from),
                _ => {}
            }
        }
        block
    }
}

/// What the status command's output amounted to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// A new status line.
    Blocks(Vec<Block>),
    /// The output could not be parsed; i3bar shows this as `Error: <message>`.
    Error(String),
}

#[derive(Debug)]
enum Mode {
    /// Waiting for the first line.
    Detect,
    Plain,
    /// After the header; `in_array` once the endless array has started.
    Json { in_array: bool },
}

/// Incremental parser for a status command's stdout.
#[derive(Debug)]
pub struct StatusParser {
    mode: Mode,
    header: Option<Header>,
    buf: Vec<u8>,
}

impl Default for StatusParser {
    fn default() -> Self {
        StatusParser { mode: Mode::Detect, header: None, buf: Vec::new() }
    }
}

/// Header bigger than this without being complete: give up waiting and treat the input as text.
const MAX_HEADER: usize = 64 * 1024;

fn skip_whitespace(buf: &[u8], mut pos: usize) -> usize {
    while pos < buf.len() && buf[pos].is_ascii_whitespace() {
        pos += 1;
    }
    pos
}

/// The length of the JSON array or object at the start of `buf`, if it is complete.
fn value_len(buf: &[u8]) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in buf.iter().enumerate() {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

impl StatusParser {
    /// The JSON header, once the output turned out to be JSON.
    pub fn header(&self) -> Option<&Header> {
        self.header.as_ref()
    }

    /// Whether the status command asked for click events.
    pub fn wants_clicks(&self) -> bool {
        self.header().is_some_and(|h| h.click_events)
    }

    /// Feeds output of the status command; returns the status lines (or errors) it completed.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Update> {
        self.buf.extend_from_slice(bytes);
        let mut updates = Vec::new();
        loop {
            match self.mode {
                Mode::Detect => {
                    if !self.detect() {
                        return updates;
                    }
                }
                Mode::Plain => {
                    // Like i3bar, only the latest line counts.
                    let Some(end) = self.buf.iter().rposition(|&b| b == b'\n') else { return updates };
                    let lines: Vec<u8> = self.buf.drain(..=end).collect();
                    let text = String::from_utf8_lossy(&lines);
                    if let Some(line) = text.lines().rev().find(|l| !l.trim().is_empty()) {
                        updates.push(Update::Blocks(vec![Block::text(line.trim_end_matches('\r'))]));
                    }
                    return updates;
                }
                Mode::Json { in_array } => {
                    let mut pos = skip_whitespace(&self.buf, 0);
                    if in_array {
                        while pos < self.buf.len() && (self.buf[pos] == b',' || self.buf[pos].is_ascii_whitespace()) {
                            pos += 1;
                        }
                    }
                    self.buf.drain(..pos);
                    let Some(&first) = self.buf.first() else { return updates };
                    match (in_array, first) {
                        (false, b'[') => {
                            self.buf.remove(0);
                            self.mode = Mode::Json { in_array: true };
                        }
                        (true, b']') => {
                            self.buf.remove(0);
                            self.mode = Mode::Json { in_array: false };
                        }
                        (true, b'[') => {
                            let Some(len) = value_len(&self.buf) else { return updates };
                            let line: Vec<u8> = self.buf.drain(..len).collect();
                            updates.push(match serde_json::from_slice::<Vec<Value>>(&line) {
                                Ok(blocks) => Update::Blocks(blocks.iter().map(Block::from_json).collect()),
                                Err(err) => Update::Error(format!("Could not parse JSON ({err})")),
                            });
                        }
                        _ => {
                            let snippet = String::from_utf8_lossy(&self.buf[..self.buf.len().min(40)]).into_owned();
                            self.buf.clear();
                            updates.push(Update::Error(format!("Could not parse JSON (unexpected input: {snippet})")));
                            return updates;
                        }
                    }
                }
            }
        }
    }

    /// Decides between JSON and plain text from the first line. Returns false while undecided.
    fn detect(&mut self) -> bool {
        let start = skip_whitespace(&self.buf, 0);
        if start == self.buf.len() {
            return false;
        }
        if self.buf[start] != b'{' {
            self.mode = Mode::Plain;
            return true;
        }
        let mut stream = serde_json::Deserializer::from_slice(&self.buf[start..]).into_iter::<Value>();
        let header = match stream.next() {
            Some(Ok(Value::Object(map))) => {
                let int = |key: &str, default: i64| map.get(key).and_then(Value::as_i64).unwrap_or(default);
                Some(Header {
                    version: int("version", 0),
                    click_events: map.get("click_events").and_then(Value::as_bool).unwrap_or(false),
                    // SIGSTOP and SIGCONT.
                    stop_signal: int("stop_signal", 19),
                    cont_signal: int("cont_signal", 18),
                })
            }
            Some(Err(err)) if err.is_eof() && self.buf.len() < MAX_HEADER => return false,
            _ => None,
        };
        match header.filter(|h| h.version > 0) {
            Some(header) => {
                let consumed = start + stream.byte_offset();
                self.buf.drain(..consumed);
                self.header = Some(header);
                self.mode = Mode::Json { in_array: false };
            }
            None => self.mode = Mode::Plain,
        }
        true
    }
}

/// A click on a block, as sent to the status command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Click {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    pub button: u32,
    pub modifiers: Vec<String>,
    /// Global coordinates of the click.
    pub x: i32,
    pub y: i32,
    /// Coordinates in the block.
    pub relative_x: i32,
    pub relative_y: i32,
    /// Coordinates on the bar.
    pub output_x: i32,
    pub output_y: i32,
    /// The block's size.
    pub width: i32,
    pub height: i32,
}

/// Writes click events as i3bar does: an endless JSON array, one event per line.
#[derive(Debug, Default)]
pub struct ClickWriter {
    started: bool,
}

impl ClickWriter {
    /// The bytes to write for `click`.
    pub fn encode(&mut self, click: &Click) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            out.extend_from_slice(b"[\n");
        } else {
            out.push(b',');
        }
        out.extend(serde_json::to_vec(click).expect("click serializes"));
        out.push(b'\n');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(updates: &[Update]) -> Vec<Vec<String>> {
        updates
            .iter()
            .map(|u| match u {
                Update::Blocks(b) => b.iter().map(|b| b.full_text.clone()).collect(),
                Update::Error(e) => vec![format!("ERROR {e}")],
            })
            .collect()
    }

    #[test]
    fn plain_text_takes_the_latest_line() {
        let mut p = StatusParser::default();
        assert!(p.push(b"load 0.").is_empty());
        assert_eq!(blocks(&p.push(b"5\n")), [["load 0.5"]]);
        assert_eq!(blocks(&p.push(b"one\ntwo\nthr")), [["two"]]);
        assert_eq!(blocks(&p.push(b"ee\r\n")), [["three"]]);
        assert!(p.header().is_none());
    }

    #[test]
    fn json_without_version_is_plain_text() {
        let mut p = StatusParser::default();
        assert_eq!(blocks(&p.push(b"{\"foo\": 1}\n")), [["{\"foo\": 1}"]]);
    }

    #[test]
    fn i3status_stream() {
        let mut p = StatusParser::default();
        let mut all = Vec::new();
        // Split at arbitrary points, like reads from a pipe.
        let input = concat!(
            "{\"version\":1,\"click_events\":true}\n[\n",
            "[{\"name\":\"disk_info\",\"instance\":\"/\",\"markup\":\"none\",\"full_text\":\"12.3 GiB\"},",
            "{\"name\":\"load\",\"full_text\":\"0.42\",\"color\":\"#00FF00\"}]\n",
            ",[{\"full_text\":\"a ] \\\" [ b\"}]\n",
        );
        for chunk in input.as_bytes().chunks(7) {
            all.extend(p.push(chunk));
        }
        assert_eq!(p.header(), Some(&Header { version: 1, click_events: true, stop_signal: 19, cont_signal: 18 }));
        assert_eq!(blocks(&all), vec![vec!["12.3 GiB", "0.42"], vec!["a ] \" [ b"]]);
        let Update::Blocks(first) = &all[0] else { panic!() };
        assert_eq!(first[0].name.as_deref(), Some("disk_info"));
        assert_eq!(first[0].instance.as_deref(), Some("/"));
        assert!(!first[0].markup);
        assert_eq!(first[1].color.as_deref(), Some("#00FF00"));
    }

    #[test]
    fn header_and_first_line_in_one_read() {
        let mut p = StatusParser::default();
        let updates = p.push(b"{ \"version\": 1, \"stop_signal\": 10 } [ [ {\"full_text\": \"x\"} ] ");
        assert_eq!(blocks(&updates), [["x"]]);
        assert_eq!(p.header().unwrap().stop_signal, 10);
        assert!(!p.wants_clicks());
    }

    #[test]
    fn all_block_keys() {
        let v: Value = serde_json::from_str(
            r##"{"FULL_TEXT":"<b>x</b>","short_text":"s","background":"#111111","border":"#222222","border_top":0,
                "border_left":3,"min_width":"100%","align":"center","urgent":true,"separator":false,
                "separator_block_width":20,"markup":"pango","unknown":[1,2]}"##,
        )
        .unwrap();
        let b = Block::from_json(&v);
        assert_eq!(b.full_text, "<b>x</b>");
        assert_eq!(b.short_text.as_deref(), Some("s"));
        assert_eq!((b.border_top, b.border_right, b.border_bottom, b.border_left), (0, 1, 1, 3));
        assert_eq!(b.min_width, Some(MinWidth::Text("100%".into())));
        assert_eq!(b.align, Align::Center);
        assert!(b.urgent && !b.separator && b.markup);
        assert_eq!(b.separator_block_width, Some(20));
        assert_eq!(b.background.as_deref(), Some("#111111"));
        assert_eq!(b.border.as_deref(), Some("#222222"));

        let b = Block::from_json(&serde_json::json!({ "min_width": 40, "align": "right" }));
        assert_eq!(b.full_text, "SPEC VIOLATION: full_text is NULL!");
        assert_eq!((b.min_width, b.align), (Some(MinWidth::Pixels(40)), Align::Right));
    }

    #[test]
    fn bad_json_is_an_error() {
        let mut p = StatusParser::default();
        let updates = p.push(b"{\"version\":1}\n[\n[{\"full_text\": }]\n");
        assert!(matches!(&updates[..], [Update::Error(e)] if e.starts_with("Could not parse JSON")));
        // The stream recovers with the next status line.
        assert_eq!(blocks(&p.push(b",[{\"full_text\":\"ok\"}]\n")), [["ok"]]);
    }

    #[test]
    fn click_events_like_i3bar() {
        let mut w = ClickWriter::default();
        let click = Click {
            name: Some("load".into()),
            instance: None,
            button: 1,
            modifiers: vec![],
            x: 1210,
            y: 9,
            relative_x: 10,
            relative_y: 9,
            output_x: 1210,
            output_y: 9,
            width: 30,
            height: 19,
        };
        let first = String::from_utf8(w.encode(&click)).unwrap();
        assert_eq!(
            first,
            "[\n{\"name\":\"load\",\"button\":1,\"modifiers\":[],\"x\":1210,\"y\":9,\"relative_x\":10,\"relative_y\":9,\"output_x\":1210,\"output_y\":9,\"width\":30,\"height\":19}\n"
        );
        let second = String::from_utf8(w.encode(&click)).unwrap();
        assert!(second.starts_with(",{\"name\":\"load\""));
    }
}
