//! Running i3 commands against the tree.
//!
//! Commands change the tree directly. Anything the tree cannot do itself (spawning processes, closing
//! clients, switching binding modes, exiting) comes back as an [`Effect`] for the compositor.

use ri3_config::command::{Command, CommandList, KillMode};
use ri3_ipc::reply::CommandResult;

use crate::con::{Owner, WindowId};
use crate::tree::Tree;

/// Something the compositor has to do on behalf of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Start `command` with `sh -c` in the owner's session environment.
    Exec { command: String, no_startup_id: bool, owner: Owner },
    /// Close a window: politely (`window`, xdg close) or by killing its client (`client`).
    Kill { window: WindowId, mode: KillMode },
    /// Switch the active binding mode.
    Mode { name: String },
    Exit,
    Reload,
    Restart,
    /// Forwarded to bars over IPC (`bar mode|hidden_state`).
    Bar { command: Command },
    /// Move the pointer (mouse_warping), in absolute logical coordinates.
    WarpPointer { x: i32, y: i32 },
}

/// The outcome of a command string: one IPC result per operation, plus effects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutcome {
    pub results: Vec<CommandResult>,
    pub effects: Vec<Effect>,
}

impl CommandOutcome {
    fn ok(&mut self) {
        self.results.push(CommandResult { success: true, ..Default::default() });
    }

    fn error(&mut self, message: impl Into<String>) {
        self.results.push(CommandResult { success: false, error: Some(message.into()), ..Default::default() });
    }
}

impl Tree {
    /// Parses and runs an i3 command string for `owner` (the user or an agent session).
    pub fn run_command_str(&mut self, input: &str, owner: &Owner) -> CommandOutcome {
        self.run_commands(&CommandList::parse(input), owner)
    }

    /// Runs parsed commands for `owner`. Operations before a syntax error still run, like in i3.
    pub fn run_commands(&mut self, list: &CommandList, owner: &Owner) -> CommandOutcome {
        let mut out = CommandOutcome::default();
        for group in &list.groups {
            for op in &group.ops {
                self.run_op(op, owner, &mut out);
            }
        }
        if let Some(err) = &list.error {
            out.results.push(CommandResult {
                success: false,
                parse_error: true,
                error: Some(err.message.clone()),
                input: Some(err.input.clone()),
                errorposition: Some(err.position.clone()),
            });
        }
        out
    }

    fn run_op(&mut self, op: &Command, owner: &Owner, out: &mut CommandOutcome) {
        match op {
            Command::Exec { command, no_startup_id } => {
                out.effects.push(Effect::Exec { command: command.clone(), no_startup_id: *no_startup_id, owner: owner.clone() });
                out.ok();
            }
            Command::Nop { .. } => out.ok(),
            Command::Exit => {
                out.effects.push(Effect::Exit);
                out.ok();
            }
            Command::Reload => {
                out.effects.push(Effect::Reload);
                out.ok();
            }
            Command::Restart => {
                out.effects.push(Effect::Restart);
                out.ok();
            }
            Command::Mode { name } => {
                out.effects.push(Effect::Mode { name: name.clone() });
                out.ok();
            }
            other => out.error(format!("not implemented yet: {other:?}")),
        }
    }
}
