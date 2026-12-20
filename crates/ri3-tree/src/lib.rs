//! ri3's layout tree.
//!
//! The observable behaviour follows i3 4.25 (tree shape in IPC replies, where windows open, layout
//! rectangles, focus rules), but the tree tracks focus per owner so agent sessions and the user never
//! move each other's focus.

pub mod commands;
pub mod con;
pub mod dump;
pub mod event;
pub mod ewmh;
mod floating;
mod groups;
pub mod id_map;
pub mod manage;
mod matcher;
pub mod mouse;
mod outputs;
pub mod rect;
pub mod render;
mod saved;
pub mod settings;
pub mod snapshot;
pub mod transaction;
pub mod tree;

pub use commands::{CommandOutcome, Effect};
pub use con::{ConId, ConKind, Dock, Layout, Owner, ReservedEdges, WindowId, WindowInfo};
pub use event::IpcEvent;
pub use id_map::{IdMap, IdSet};
pub use rect::Rect;
pub use saved::{SavedTree, SavedTreeRef};
pub use settings::Settings;
pub use tree::Tree;

#[cfg(test)]
mod tests;
