//! Running i3 commands against the tree.
//!
//! Commands change the tree directly. Anything the tree cannot do itself (spawning processes, closing
//! clients, switching binding modes, exiting) comes back as an [`Effect`] for the compositor.
//!
//! Every command runs for an [`Owner`]: it starts from that owner's focus, only sees and changes that owner's
//! containers, workspaces and outputs, and only moves that owner's focus. For the user alone this is exactly
//! i3's behaviour; agents get the same semantics inside their own part of the tree.

mod floating;
mod focus;
mod gaps;
mod layout;
mod marks;
mod movement;
mod resize;
mod scratchpad;
mod transfer;
mod workspace;

#[cfg(test)]
mod tests;

use ri3_config::command::{Command, CommandList, KillMode};
use ri3_ipc::reply::CommandResult;

use crate::con::{ConId, ConKind, Owner, WindowId};
use crate::tree::Tree;

/// Something the compositor has to do on behalf of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Start `command` with `sh -c` in the owner's session environment.
    Exec {
        command: String,
        no_startup_id: bool,
        owner: Owner,
    },
    /// Close a window: politely (`window`, xdg close) or by killing its client (`client`).
    Kill {
        window: WindowId,
        mode: KillMode,
    },
    /// Switch the active binding mode.
    Mode {
        name: String,
    },
    Exit,
    Reload,
    Restart,
    /// Forwarded to bars over IPC (`bar mode|hidden_state|controls`).
    Bar {
        command: Command,
    },
    /// Move the pointer (mouse_warping), in absolute logical coordinates.
    WarpPointer {
        x: i32,
        y: i32,
    },
    /// Turn monitors off or on (`output <name|*> power …`).
    OutputPower {
        output: String,
        power: ri3_config::command::ToggleAction,
    },
    /// Whether a window gets ri3's keys when it asks for them.
    ShortcutsInhibitor {
        window: WindowId,
        enable: bool,
    },
    /// Warmer colors on all monitors (`night_light …`).
    NightLight {
        action: ri3_config::command::ToggleAction,
        kelvin: Option<u32>,
    },
    /// No idle timeouts (`stay_awake …`).
    StayAwake {
        action: ri3_config::command::ToggleAction,
    },
    /// Press a shortcut of an app (`global <app_id> <shortcut_id>`).
    AppShortcut {
        app_id: String,
        shortcut: String,
    },
}

/// The outcome of a command string: one IPC result per operation, plus effects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutcome {
    pub results: Vec<CommandResult>,
    pub effects: Vec<Effect>,
    /// Whether any operation could have changed the tree or compositor layout/state.
    pub tree_changed: bool,
}

impl CommandOutcome {
    fn ok(&mut self) {
        self.result(true);
    }

    /// `{"success": <success>}` without an error message, as i3 answers some failures.
    fn result(&mut self, success: bool) {
        self.results.push(CommandResult { success, ..Default::default() });
    }

    fn error(&mut self, message: impl Into<String>) {
        self.results.push(CommandResult { success: false, error: Some(message.into()), ..Default::default() });
    }
}

/// What an operation works on: the owner, and the containers its criteria matched.
struct Ctx<'a> {
    owner: &'a Owner,
    /// `None` without criteria (i3's empty match, meaning "the focused container"); otherwise the matched
    /// containers or why the criteria are invalid.
    matched: Option<&'a Result<Vec<ConId>, String>>,
}

impl Ctx<'_> {
    fn has_criteria(&self) -> bool {
        self.matched.is_some()
    }
}

impl Tree {
    /// Parses and runs an i3 command string for `owner` (the user or an agent session).
    pub fn run_command_str(&mut self, input: &str, owner: &Owner) -> CommandOutcome {
        self.run_commands(&CommandList::parse(input), owner)
    }

    /// Runs parsed commands for `owner`. Criteria are matched once per `;`-separated command, before its
    /// `,`-chained operations run; operations without criteria act on the owner's focused container at the
    /// time they run. Operations before a syntax error still run, like in i3.
    pub fn run_commands(&mut self, list: &CommandList, owner: &Owner) -> CommandOutcome {
        let effects_start = self.pending_effects.len();
        let output_before = self.focused_output(&Owner::User);
        let mut out = CommandOutcome::default();
        self.execute(list, owner, &mut out);
        if owner == &Owner::User {
            self.warp_pointer_if_output_changed(output_before);
        }
        out.effects = self.pending_effects.split_off(effects_start);
        self.announce_focus();
        out
    }

    /// Runs the operations, leaving their effects queued in `pending_effects`; [`Tree::run_commands`] then
    /// does what i3 does when it renders after a command (pointer warping, the `window::focus` event).
    pub(crate) fn execute(&mut self, list: &CommandList, owner: &Owner, out: &mut CommandOutcome) {
        for group in &list.groups {
            let matched = group.criteria.as_ref().map(|c| self.matching_containers(c, owner));
            let ctx = Ctx { owner, matched: matched.as_ref() };
            for op in &group.ops {
                if !matches!(op, Command::Exec { .. } | Command::Nop { .. } | Command::Debuglog { .. } | Command::Shmlog { .. }) {
                    out.tree_changed = true;
                }
                self.run_op(op, &ctx, out);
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
    }

    /// The containers an operation applies to (i3's `HANDLE_EMPTY_MATCH`): the matched ones, or the owner's
    /// focused container without criteria. Invalid criteria produce i3's `Invalid match` error.
    fn targets(&self, ctx: &Ctx, out: &mut CommandOutcome) -> Option<Vec<ConId>> {
        match ctx.matched {
            None => Some(self.focused(ctx.owner).into_iter().collect()),
            Some(Ok(matched)) => Some(matched.iter().copied().filter(|&c| self.exists(c)).collect()),
            Some(Err(error)) => {
                out.error(format!("Invalid match: {error}"));
                None
            }
        }
    }

    /// The owner's focused container, or an error for owners without any output yet.
    fn focused_or_error(&self, ctx: &Ctx, out: &mut CommandOutcome) -> Option<ConId> {
        let focused = self.focused(ctx.owner);
        if focused.is_none() {
            out.error("There is no focused container (no output)");
        }
        focused
    }

    fn run_op(&mut self, op: &Command, ctx: &Ctx, out: &mut CommandOutcome) {
        match op {
            Command::AppendLayout { .. } => out.error("append_layout is not supported by ri3"),
            Command::BarControls { .. } | Command::BarHiddenState { .. } | Command::BarMode { .. } => {
                self.effect(Effect::Bar { command: op.clone() }, out)
            }
            Command::Border { action, width } => self.cmd_border(ctx, *action, *width, out),
            Command::Debuglog { .. } => out.ok(),
            Command::Exec { command, no_startup_id } => self.cmd_exec(ctx, command, *no_startup_id, out),
            Command::Exit => self.effect(Effect::Exit, out),
            Command::Floating { action } => self.cmd_floating(ctx, *action, out),
            Command::Focus { workspace } => self.cmd_focus(ctx, *workspace, out),
            Command::FocusDirection { direction } => self.cmd_focus_direction(ctx, *direction, out),
            Command::FocusLevel { level } => self.cmd_focus_level(ctx, *level, out),
            Command::FocusOutput { outputs } => self.cmd_focus_output(ctx, outputs, out),
            Command::FocusSibling { direction } => self.cmd_focus_sibling(ctx, *direction, out),
            Command::FocusWindowMode { mode } => self.cmd_focus_window_mode(ctx, *mode, out),
            Command::Fullscreen { action, global } => self.cmd_fullscreen(ctx, *action, *global, out),
            Command::Gaps { kind, scope, mode, pixels } => self.cmd_gaps(ctx, *kind, *scope, *mode, *pixels, out),
            Command::Kill { mode } => self.cmd_kill(ctx, *mode, out),
            Command::Layout { layout } => self.cmd_layout(ctx, *layout, out),
            Command::LayoutToggle { toggle } => self.cmd_layout_toggle(ctx, toggle, out),
            Command::Mark { mark, mode, toggle } => self.cmd_mark(ctx, mark, *mode, *toggle, out),
            Command::Mode { name } => {
                if ctx.owner == &Owner::User {
                    if let Some(&(_, pango)) = self.settings.modes.iter().find(|(n, _)| n == name) {
                        self.push_event(crate::event::Event::mode(name.clone(), pango));
                    } else if name == "default" {
                        self.push_event(crate::event::Event::mode(name.clone(), false));
                    }
                }
                self.effect(Effect::Mode { name: name.clone() }, out);
            }
            Command::Global { app_id, shortcut } => {
                self.effect(Effect::AppShortcut { app_id: app_id.clone(), shortcut: shortcut.clone() }, out)
            }
            Command::MoveConToMark { mark } => self.cmd_move_con_to_mark(ctx, mark, out),
            Command::MoveConToOutput { outputs, workspace } => {
                self.cmd_move_con_to_output(ctx, outputs, *workspace, out)
            }
            Command::MoveConToWorkspace { workspace } => self.cmd_move_con_to_workspace(ctx, *workspace, out),
            Command::MoveConToWorkspaceBackAndForth => self.cmd_move_con_to_workspace_back_and_forth(ctx, out),
            Command::MoveConToWorkspaceName { name, no_auto_back_and_forth } => {
                self.cmd_move_con_to_workspace_name(ctx, name, *no_auto_back_and_forth, out)
            }
            Command::MoveConToWorkspaceNumber { number, name, no_auto_back_and_forth } => {
                self.cmd_move_con_to_workspace_number(ctx, *number, name, *no_auto_back_and_forth, out)
            }
            Command::MoveDirection { direction, amount, unit } => {
                self.cmd_move_direction(ctx, (*direction).into(), *amount, *unit, out)
            }
            Command::MoveScratchpad => self.cmd_move_scratchpad(ctx, out),
            Command::MoveWindowToCenter { absolute } => self.cmd_move_window_to_center(ctx, *absolute, out),
            Command::MoveWindowToMouse => self.cmd_move_window_to_mouse(ctx, out),
            Command::MoveWindowToPosition { x, x_unit, y, y_unit } => {
                self.cmd_move_window_to_position(ctx, (*x, *x_unit), (*y, *y_unit), out)
            }
            Command::NightLight { action, kelvin } => {
                self.effect(Effect::NightLight { action: *action, kelvin: *kelvin }, out)
            }
            Command::Nop { .. } => out.ok(),
            Command::OutputPower { output, power } => {
                self.effect(Effect::OutputPower { output: output.clone(), power: *power }, out)
            }
            Command::Open => self.cmd_open(ctx, out),
            Command::Reload => self.effect(Effect::Reload, out),
            Command::RenameWorkspace { old_name, new_name } => {
                self.cmd_rename_workspace(ctx, old_name.as_deref(), new_name, out)
            }
            Command::Resize { way, direction, px, ppt } => self.cmd_resize(ctx, *way, *direction, *px, *ppt, out),
            Command::ResizeSet { width, width_unit, height, height_unit } => {
                self.cmd_resize_set(ctx, (*width, *width_unit), (*height, *height_unit), out)
            }
            Command::Restart => self.effect(Effect::Restart, out),
            Command::ScratchpadShow => self.cmd_scratchpad_show(ctx, out),
            Command::Shmlog { argument } => match argument {
                ri3_config::command::ShmlogArgument::Size(None) => {
                    out.error("Failed to parse the argument into a shmlog size.")
                }
                _ => out.ok(),
            },
            Command::ShortcutsInhibitor { enable } => self.cmd_shortcuts_inhibitor(ctx, *enable, out),
            Command::Split { direction } => self.cmd_split(ctx, *direction, out),
            Command::StayAwake { action } => self.effect(Effect::StayAwake { action: *action }, out),
            Command::Sticky { action } => self.cmd_sticky(ctx, *action, out),
            Command::Swap { target } => self.cmd_swap(ctx, target, out),
            Command::TitleFormat { format } => self.cmd_title_format(ctx, format.as_deref(), out),
            Command::TitleWindowIcon { icon } => self.cmd_title_window_icon(ctx, *icon, out),
            Command::Unmark { mark } => self.cmd_unmark(ctx, mark.as_deref(), out),
            Command::Workspace { workspace } => self.cmd_workspace(ctx, *workspace, out),
            Command::WorkspaceBackAndForth => self.cmd_workspace_back_and_forth(ctx, out),
            Command::WorkspaceName { name, no_auto_back_and_forth } => {
                self.cmd_workspace_name(ctx, name, *no_auto_back_and_forth, out)
            }
            Command::WorkspaceNumber { number, name, no_auto_back_and_forth } => {
                self.cmd_workspace_number(ctx, *number, name, *no_auto_back_and_forth, out)
            }
        }
    }

    fn effect(&mut self, effect: Effect, out: &mut CommandOutcome) {
        self.pending_effects.push(effect);
        out.ok();
    }

    /// `shortcuts_inhibitor enable|disable`: for the windows among the targets.
    fn cmd_shortcuts_inhibitor(&mut self, ctx: &Ctx, enable: bool, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        let windows: Vec<WindowId> =
            targets.iter().filter_map(|&con| self.get(con).window.as_ref().and_then(|w| w.id)).collect();
        if windows.is_empty() && !targets.is_empty() {
            return out.error("Only windows can have a shortcuts inhibitor");
        }
        let effects = windows.into_iter().map(|window| Effect::ShortcutsInhibitor { window, enable });
        self.pending_effects.extend(effects);
        out.ok();
    }

    /// `exec`: once per matched container, or once without criteria.
    fn cmd_exec(&mut self, ctx: &Ctx, command: &str, no_startup_id: bool, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        let runs = if ctx.has_criteria() { targets.len() } else { 1 };
        for _ in 0..runs {
            let exec = Effect::Exec { command: command.to_string(), no_startup_id, owner: ctx.owner.clone() };
            self.pending_effects.push(exec);
        }
        out.ok();
    }

    /// `kill`: asks every window below each target to close (i3's `con_close`); empty containers close right
    /// away. For a workspace, all its children are closed.
    fn cmd_kill(&mut self, ctx: &Ctx, mode: KillMode, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            match self.get(con).kind {
                ConKind::Output | ConKind::Root | ConKind::Dockarea => {}
                ConKind::Workspace => {
                    for child in self.get(con).focus.clone() {
                        self.kill_con(child, mode);
                    }
                }
                ConKind::Con | ConKind::FloatingCon => {
                    self.kill_con(con, mode);
                }
            }
        }
        out.ok();
    }

    /// i3's `tree_close_internal` with a kill mode: windows get an [`Effect::Kill`] and close once their
    /// client is gone; containers close now if nothing below them waits for a client. Returns whether `con`
    /// is gone.
    fn kill_con(&mut self, con: ConId, mode: KillMode) -> bool {
        if !self.exists(con) {
            return true;
        }
        let mut waiting = false;
        for child in self.get(con).nodes.clone() {
            waiting |= !self.kill_con(child, mode);
        }
        if waiting {
            return false;
        }
        // Closing the last empty child closes its parent too.
        if !self.exists(con) {
            return true;
        }
        if let Some(window) = &self.get(con).window {
            if let Some(id) = window.id {
                self.pending_effects.push(Effect::Kill { window: id, mode });
            }
            return false;
        }
        self.close(con);
        true
    }

    /// `open`: a new empty container next to the focused one, focused. i3 also answers with its id, which
    /// ri3's `RUN_COMMAND` reply type has no field for.
    fn cmd_open(&mut self, ctx: &Ctx, out: &mut CommandOutcome) {
        let Some(focused) = self.focused_or_error(ctx, out) else { return };
        let con = self.open_con(focused);
        self.activate(con, ctx.owner);
        out.ok();
    }
}
