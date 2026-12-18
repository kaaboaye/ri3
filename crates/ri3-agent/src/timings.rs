//! Opt-in per-phase timing instrumentation for benchmarks (`RI3_AGENT_TIMINGS_FILE=/path/to/file.jsonl`).
//! When the environment variable is unset or empty, every hook is an immediate no-op.

use std::cell::RefCell;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

fn path() -> Option<&'static PathBuf> {
    PATH.get_or_init(|| std::env::var_os("RI3_AGENT_TIMINGS_FILE").filter(|v| !v.is_empty()).map(PathBuf::from)).as_ref()
}

pub fn enabled() -> bool {
    path().is_some()
}

#[derive(Default)]
struct Record {
    started: Option<Instant>,
    parse_us: u64,
    connect_us: u64,
    action_us: u64,
    settle_us: u64,
    capture_us: u64,
    encode_us: u64,
    base64_us: u64,
    shot_ipc_us: u64,
    in_settle: bool,
}

thread_local! {
    static CURRENT: RefCell<Record> = RefCell::new(Record::default());
}

fn us(d: Duration) -> u64 {
    d.as_micros() as u64
}

pub fn begin() {
    if !enabled() {
        return;
    }
    CURRENT.with(|cell| {
        *cell.borrow_mut() = Record { started: Some(Instant::now()), ..Record::default() };
    });
}

pub fn parsed() {
    if !enabled() {
        return;
    }
    CURRENT.with(|cell| {
        let mut r = cell.borrow_mut();
        if let Some(started) = r.started {
            r.parse_us = us(started.elapsed());
        }
    });
}

pub fn add_connect(d: Duration) {
    if !enabled() {
        return;
    }
    CURRENT.with(|cell| cell.borrow_mut().connect_us += us(d));
}

pub fn add_ipc(d: Duration, compositor: Option<&Value>, is_image: bool) {
    if !enabled() {
        return;
    }
    CURRENT.with(|cell| {
        let mut r = cell.borrow_mut();
        let dur_us = us(d);
        if is_image {
            if let Some(t) = compositor {
                let s_us = t["settle_us"].as_u64().unwrap_or(0);
                r.settle_us += s_us;
                r.shot_ipc_us += dur_us.saturating_sub(s_us);
                r.capture_us += t["capture_us"].as_u64().unwrap_or(0);
                r.encode_us += t["encode_us"].as_u64().unwrap_or(0);
                r.base64_us += t["base64_us"].as_u64().unwrap_or(0);
            } else {
                r.shot_ipc_us += dur_us;
            }
        } else if !r.in_settle {
            r.action_us += dur_us;
        }
    });
}

pub struct SettleGuard {
    started: Option<Instant>,
    connect_before: u64,
}

pub fn enter_settle() -> SettleGuard {
    if !enabled() {
        return SettleGuard { started: None, connect_before: 0 };
    }
    let connect_before = CURRENT.with(|cell| {
        let mut r = cell.borrow_mut();
        r.in_settle = true;
        r.connect_us
    });
    SettleGuard { started: Some(Instant::now()), connect_before }
}

impl Drop for SettleGuard {
    fn drop(&mut self) {
        let Some(started) = self.started else { return };
        let elapsed = us(started.elapsed());
        CURRENT.with(|cell| {
            let mut r = cell.borrow_mut();
            r.in_settle = false;
            let connect_during = r.connect_us.saturating_sub(self.connect_before);
            r.settle_us += elapsed.saturating_sub(connect_during);
        });
    }
}

pub fn finish(tool: &str, send_dur: Duration) {
    let Some(path) = path() else { return };
    let line = CURRENT.with(|cell| {
        let r = cell.borrow();
        let server_us = r.started.map_or(0, |s| us(s.elapsed()));
        json!({
            "tool": tool,
            "server_us": server_us,
            "parse_us": r.parse_us,
            "connect_us": r.connect_us,
            "action_us": r.action_us,
            "settle_us": r.settle_us,
            "capture_us": r.capture_us,
            "encode_us": r.encode_us,
            "base64_us": r.base64_us,
            "shot_ipc_us": r.shot_ipc_us,
            "send_us": us(send_dur),
        })
        .to_string()
    });
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}
