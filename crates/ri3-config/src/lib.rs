//! i3-compatible config and command parsing.
//!
//! The grammar comes from i3's own parser specs (`specs/`, BSD-3-Clause, see `specs/LICENSE-i3`), interpreted
//! by [`parser`]. The output is a list of [`parser::Call`]s named like i3's C functions (`cfg_binding`,
//! `cmd_focus`, …), which the semantic layers turn into typed values: [`config`] for config files, [`command`]
//! for command strings and [`criteria`] for the `[…]` window criteria both use. [`output_name`] and [`x11_tools`]
//! translate what i3 configs take from X11.

pub mod command;
pub mod config;
pub mod criteria;
pub mod output_name;
pub mod parser;
pub mod preprocess;
pub mod spec;
mod util;
pub mod x11_tools;

pub use command::{Command, CommandGroup, CommandList};
pub use config::{Config, Diagnostic, LoadError, LoadResult};
pub use criteria::Criteria;
pub use parser::{Call, CommandError, CommandParse, ConfigError, ConfigEvent, Value, parse_command, parse_config};
