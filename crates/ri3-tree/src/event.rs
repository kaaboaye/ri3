//! IPC events produced by tree changes.

use ri3_ipc::EventType;

use crate::con::ConId;
use crate::tree::Tree;

/// An event as recorded during a change; containers are serialized right away because they may be gone
/// by the time the event is sent.
#[derive(Debug, Clone)]
pub enum Event {
    Workspace { change: &'static str, current: Option<ConId>, old: Option<ConId> },
    Window { change: &'static str, con: ConId },
    Output,
}

impl Event {
    pub fn workspace(change: &'static str, current: Option<ConId>, old: Option<ConId>) -> Event {
        Event::Workspace { change, current, old }
    }

    pub fn window(change: &'static str, con: ConId) -> Event {
        Event::Window { change, con }
    }

    pub fn output_change() -> Event {
        Event::Output
    }
}

/// A serialized event ready to send to subscribers.
#[derive(Debug, Clone, PartialEq)]
pub struct IpcEvent {
    pub event_type: EventType,
    pub payload: serde_json::Value,
}

impl Tree {
    pub(crate) fn serialize_event(&self, event: Event) -> IpcEvent {
        let node = |c: Option<ConId>| match c {
            Some(c) if self.exists(c) => self.dump_node(c),
            _ => serde_json::Value::Null,
        };
        match event {
            Event::Workspace { change, current, old } => IpcEvent {
                event_type: EventType::Workspace,
                payload: serde_json::json!({ "change": change, "current": node(current), "old": node(old) }),
            },
            Event::Window { change, con } => IpcEvent {
                event_type: EventType::Window,
                payload: serde_json::json!({ "change": change, "container": node(Some(con)) }),
            },
            Event::Output => IpcEvent {
                event_type: EventType::Output,
                payload: serde_json::json!({ "change": "unspecified" }),
            },
        }
    }
}
