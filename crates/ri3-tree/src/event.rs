//! IPC events produced by tree changes.

use ri3_ipc::EventType;
use serde::Serialize;

use crate::con::ConId;
use crate::dump::DumpNode;
use crate::tree::Tree;

/// An event as recorded during a change; containers are serialized right away (only when someone
/// subscribed to this event type) because they may be gone by the time the event is sent.
#[derive(Debug, Clone)]
pub enum Event {
    Workspace { change: &'static str, current: Option<ConId>, old: Option<ConId> },
    Window { change: &'static str, con: ConId },
    Mode { name: String, pango_markup: bool },
    Output,
}

impl Event {
    pub fn event_type(&self) -> EventType {
        match self {
            Event::Workspace { .. } => EventType::Workspace,
            Event::Window { .. } => EventType::Window,
            Event::Mode { .. } => EventType::Mode,
            Event::Output => EventType::Output,
        }
    }

    pub fn workspace(change: &'static str, current: Option<ConId>, old: Option<ConId>) -> Event {
        Event::Workspace { change, current, old }
    }

    pub fn window(change: &'static str, con: ConId) -> Event {
        Event::Window { change, con }
    }

    pub fn mode(name: String, pango_markup: bool) -> Event {
        Event::Mode { name, pango_markup }
    }

    pub fn output_change() -> Event {
        Event::Output
    }
}

/// A serialized JSON event ready to send to subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcEvent {
    pub event_type: EventType,
    pub change: &'static str,
    pub payload: Vec<u8>,
}

impl Tree {
    pub(crate) fn serialize_event(&self, event: Event) -> IpcEvent {
        match event {
            Event::Workspace { change, current, old } => {
                #[derive(Serialize)]
                struct WorkspacePayload<'a> {
                    change: &'static str,
                    current: Option<DumpNode<'a>>,
                    old: Option<DumpNode<'a>>,
                }
                let node = |c: Option<ConId>| c.filter(|&c| self.exists(c)).map(|c| self.node_serializer(c));
                let mut payload = Vec::with_capacity(512);
                serde_json::to_writer(&mut payload, &WorkspacePayload { change, current: node(current), old: node(old) })
                    .expect("workspace IPC event serializes");
                IpcEvent { event_type: EventType::Workspace, change, payload }
            }
            Event::Window { change, con } => {
                #[derive(Serialize)]
                struct WindowPayload<'a> {
                    change: &'static str,
                    container: Option<DumpNode<'a>>,
                }
                let container = self.exists(con).then(|| self.node_serializer(con));
                let mut payload = Vec::with_capacity(512);
                serde_json::to_writer(&mut payload, &WindowPayload { change, container })
                    .expect("window IPC event serializes");
                IpcEvent { event_type: EventType::Window, change, payload }
            }
            Event::Mode { name, pango_markup } => {
                #[derive(Serialize)]
                struct ModePayload<'a> {
                    change: &'a str,
                    pango_markup: bool,
                }
                let mut payload = Vec::with_capacity(64);
                serde_json::to_writer(&mut payload, &ModePayload { change: &name, pango_markup })
                    .expect("mode IPC event serializes");
                IpcEvent { event_type: EventType::Mode, change: "mode", payload }
            }
            Event::Output => IpcEvent {
                event_type: EventType::Output,
                change: "unspecified",
                payload: br#"{"change":"unspecified"}"#.to_vec(),
            },
        }
    }
}
