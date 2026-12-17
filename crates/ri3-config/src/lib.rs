//! i3-compatible config and command parsing.
//!
//! The grammar comes from i3's own parser specs (`specs/`, BSD-3-Clause, see `specs/LICENSE-i3`), interpreted
//! by [`parser`]. The output is a list of [`parser::Call`]s named like i3's C functions (`cfg_binding`,
//! `cmd_focus`, …), which the semantic layers turn into config and command types.

pub mod parser;
pub mod preprocess;
pub mod spec;

pub use parser::{Call, CommandError, CommandParse, ConfigError, ConfigEvent, Value, parse_command, parse_config};
