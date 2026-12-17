//! i3bar support in the compositor: `GET_BAR_CONFIG` and `barconfig_update` in i3's format, the `bar mode` and
//! `bar hidden_state` commands, sway's `bar_state_update` event for `hide` mode bars, and the bar processes.
//!
//! Like i3 starts i3bar, ri3 starts `<i3bar_command or ri3-bar> --bar_id=<id> --socket="<ipc socket>"` for every
//! `bar {}` block, at startup and on reload (after stopping the previous ones). `i3bar` itself is X11-only, so an
//! `i3bar_command` naming it runs `ri3-bar` instead.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};

use ri3_config::command::{BarHiddenStateChange, BarModeChange, Command as I3Command};
use ri3_config::config::{BarColorClass, BarConfig, BarHiddenState, BarMode, BarPosition, Color};
use ri3_ipc::{EventType, reply};
use smithay::input::keyboard::ModifiersState;
use smithay::reexports::rustix::process::{Pid, Signal, kill_process_group};

use crate::state::Ri3;

#[derive(Default)]
pub struct Bars {
    /// Running bar processes, each the leader of its own process group (with its status command).
    processes: Vec<Child>,
    /// Ids of `hide` mode bars whose modifier is held.
    shown_by_modifier: Vec<String>,
}

fn hex(color: Option<Color>) -> Option<String> {
    color.map(|c| c.to_string())
}

/// A bar's config as i3's `dump_bar_config` writes it.
pub fn bar_reply(bar: &BarConfig) -> reply::BarConfig {
    let c = &bar.colors;
    let class = |k: &BarColorClass| (hex(k.border), hex(k.background), hex(k.text));
    let (focused_workspace_border, focused_workspace_bg, focused_workspace_text) = class(&c.focused_workspace);
    let (active_workspace_border, active_workspace_bg, active_workspace_text) = class(&c.active_workspace);
    let (inactive_workspace_border, inactive_workspace_bg, inactive_workspace_text) = class(&c.inactive_workspace);
    let (urgent_workspace_border, urgent_workspace_bg, urgent_workspace_text) = class(&c.urgent_workspace);
    let (binding_mode_border, binding_mode_bg, binding_mode_text) = class(&c.binding_mode);
    let px = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
    reply::BarConfig {
        id: bar.id.clone(),
        outputs: bar.outputs.clone(),
        tray_outputs: bar.tray_outputs.clone(),
        tray_padding: bar.tray_padding,
        socket_path: bar.socket_path.clone(),
        mode: match bar.mode {
            BarMode::Dock => reply::BarMode::Dock,
            BarMode::Hide => reply::BarMode::Hide,
            BarMode::Invisible => reply::BarMode::Invisible,
        },
        hidden_state: match bar.hidden_state {
            BarHiddenState::Hide => reply::BarHiddenState::Hide,
            BarHiddenState::Show => reply::BarHiddenState::Show,
        },
        modifier: bar.modifier.bits(),
        bindings: bar
            .bindings
            .iter()
            .map(|b| reply::BarBinding { input_code: b.button, command: b.command.clone(), release: b.release })
            .collect(),
        position: match bar.position {
            BarPosition::Top => reply::BarPosition::Top,
            BarPosition::Bottom => reply::BarPosition::Bottom,
        },
        status_command: bar.status_command.clone(),
        workspace_command: bar.workspace_command.clone(),
        font: bar.font.clone(),
        bar_height: bar.height,
        padding: reply::Rect {
            x: px(bar.padding.left),
            y: px(bar.padding.top),
            width: px(bar.padding.right),
            height: px(bar.padding.bottom),
        },
        separator_symbol: bar.separator_symbol.clone(),
        workspace_buttons: bar.workspace_buttons,
        workspace_min_width: bar.workspace_min_width,
        strip_workspace_numbers: bar.strip_workspace_numbers,
        strip_workspace_name: bar.strip_workspace_name,
        binding_mode_indicator: bar.binding_mode_indicator,
        verbose: bar.verbose,
        colors: reply::BarColors {
            background: hex(c.background),
            statusline: hex(c.statusline),
            separator: hex(c.separator),
            focused_background: hex(c.focused_background),
            focused_statusline: hex(c.focused_statusline),
            focused_separator: hex(c.focused_separator),
            focused_workspace_border,
            focused_workspace_bg,
            focused_workspace_text,
            active_workspace_border,
            active_workspace_bg,
            active_workspace_text,
            inactive_workspace_border,
            inactive_workspace_bg,
            inactive_workspace_text,
            urgent_workspace_border,
            urgent_workspace_bg,
            urgent_workspace_text,
            binding_mode_border,
            binding_mode_bg,
            binding_mode_text,
        },
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The shell command that starts a bar, like i3's `"%s %s --bar_id=%s --socket=\"%s\""`.
fn bar_command_line(bar: &BarConfig, ri3_bar: &str, socket: &Path) -> String {
    let program = match bar.i3bar_command.as_deref() {
        None => format!("exec {ri3_bar}"),
        Some(command) => {
            // i3bar draws on X11; its Wayland port is ri3-bar.
            let (exec, rest) = command.strip_prefix("exec ").map_or(("", command), |rest| ("exec ", rest.trim_start()));
            match rest.strip_prefix("i3bar") {
                Some(args) if args.is_empty() || args.starts_with(char::is_whitespace) => format!("{exec}{ri3_bar}{args}"),
                _ => command.to_string(),
            }
        }
    };
    let verbose = if bar.verbose { "-V" } else { "" };
    format!("{program} {verbose} --bar_id={} --socket=\"{}\"", bar.id, socket.display())
}

/// `ri3-bar` next to the running `ri3` (a build tree or an install prefix), else from `PATH`.
fn ri3_bar_program() -> String {
    std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("ri3-bar"))
        .filter(|p| p.is_file())
        .map(|p| shell_quote(&p.display().to_string()))
        .unwrap_or_else(|| "ri3-bar".into())
}

/// The X11 modifier mask of the keyboard state, as bar configs give modifiers.
fn x11_modifiers(mods: &ModifiersState) -> u32 {
    let mut mask = 0;
    for (held, bit) in [(mods.shift, 1), (mods.ctrl, 1 << 2), (mods.alt, 1 << 3), (mods.logo, 1 << 6), (mods.iso_level3_shift, 1 << 7)]
    {
        if held {
            mask |= bit;
        }
    }
    mask
}

impl Ri3 {
    /// The `GET_BAR_CONFIG` reply: all bar ids, or one bar's config (`{"id": null}` if there is no such bar).
    pub fn bar_config_reply(&self, id: &str) -> Vec<u8> {
        let bars = &self.config.config.bars;
        // Serialized from the struct, which keeps i3's key order.
        let json = if id.is_empty() {
            serde_json::to_vec(&bars.iter().map(|b| &b.id).collect::<Vec<_>>())
        } else {
            match bars.iter().find(|b| b.id == id) {
                Some(bar) => serde_json::to_vec(&bar_reply(bar)),
                None => serde_json::to_vec(&serde_json::json!({ "id": null })),
            }
        };
        json.expect("bar config serializes")
    }

    fn broadcast_bar_config(&mut self, index: usize) {
        let json = serde_json::to_vec(&bar_reply(&self.config.config.bars[index])).expect("bar config serializes");
        self.broadcast_json(EventType::BarconfigUpdate, &json);
    }

    /// Starts one bar process per `bar {}` block.
    pub fn start_bars(&mut self) {
        let program = ri3_bar_program();
        for bar in &self.config.config.bars {
            let line = bar_command_line(bar, &program, &self.ipc_socket);
            tracing::info!(command = %line, "starting bar");
            // The session environment, as `spawn` sets it up.
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c")
                .arg(&line)
                .env("WAYLAND_DISPLAY", &self.socket_name)
                .env("XDG_SESSION_TYPE", "wayland")
                .env("XDG_CURRENT_DESKTOP", "ri3")
                .env(ri3_ipc::SOCKET_ENV, &self.ipc_socket)
                .env(ri3_ipc::RI3_SOCKET_ENV, &self.ipc_socket)
                .env_remove("DISPLAY")
                .process_group(0);
            match cmd.spawn() {
                Ok(child) => self.bars.processes.push(child),
                Err(err) => tracing::warn!(?err, command = %line, "failed to start bar"),
            }
        }
    }

    /// Stops the bar processes and their status commands.
    pub fn stop_bars(&mut self) {
        for mut child in self.bars.processes.drain(..) {
            if let Ok(None) = child.try_wait() {
                let _ = kill_process_group(Pid::from_child(&child), Signal::TERM);
            }
            drop(std::thread::spawn(move || child.wait()));
        }
        self.bars.shown_by_modifier.clear();
    }

    /// After a reload: replaces the bar processes and announces each bar's config, like i3.
    pub fn restart_bars(&mut self) {
        self.stop_bars();
        for index in 0..self.config.config.bars.len() {
            self.broadcast_bar_config(index);
        }
        self.start_bars();
    }

    /// `bar mode …` and `bar hidden_state …`: changes the bars (all, or the one named) and tells them.
    pub fn bar_command(&mut self, command: &I3Command) {
        match command {
            I3Command::BarMode { mode, bar_id } => self.change_bars(bar_id.as_deref(), |bar| {
                let new = match mode {
                    BarModeChange::Set(m) => *m,
                    // i3: `(mode + 1) % 2`, so invisible toggles to hide.
                    BarModeChange::Toggle => if bar.mode == BarMode::Hide { BarMode::Dock } else { BarMode::Hide },
                };
                std::mem::replace(&mut bar.mode, new) != new
            }),
            I3Command::BarHiddenState { state, bar_id } => self.change_bars(bar_id.as_deref(), |bar| {
                let new = match state {
                    BarHiddenStateChange::Set(s) => *s,
                    BarHiddenStateChange::Toggle => match bar.hidden_state {
                        BarHiddenState::Hide => BarHiddenState::Show,
                        BarHiddenState::Show => BarHiddenState::Hide,
                    },
                };
                std::mem::replace(&mut bar.hidden_state, new) != new
            }),
            _ => {}
        }
    }

    /// Applies `change` to the bar `bar_id` (or all) and announces the bars it changed.
    fn change_bars(&mut self, bar_id: Option<&str>, mut change: impl FnMut(&mut BarConfig) -> bool) {
        let mut changed = Vec::new();
        for (index, bar) in self.config.config.bars.iter_mut().enumerate() {
            if bar_id.is_none_or(|id| id == bar.id) && change(bar) {
                changed.push(index);
            }
        }
        for index in changed {
            self.broadcast_bar_config(index);
        }
    }

    /// After keyboard input: shows or hides `hide` mode bars as their modifier is pressed or released.
    pub fn update_bar_modifiers(&mut self) {
        if !self.config.config.bars.iter().any(|b| b.mode == BarMode::Hide) && self.bars.shown_by_modifier.is_empty() {
            return;
        }
        let held = x11_modifiers(&self.seat.get_keyboard().unwrap().modifier_state());
        let mut updates = Vec::new();
        for bar in &self.config.config.bars {
            let mask = bar.modifier.bits() & 0xffff;
            let visible = bar.mode == BarMode::Hide && mask != 0 && held & mask == mask;
            let shown = self.bars.shown_by_modifier.contains(&bar.id);
            if visible != shown {
                if visible {
                    self.bars.shown_by_modifier.push(bar.id.clone());
                } else {
                    self.bars.shown_by_modifier.retain(|id| *id != bar.id);
                }
                updates.push(reply::BarStateUpdate { id: bar.id.clone(), visible_by_modifier: visible });
            }
        }
        for update in updates {
            let json = serde_json::to_vec(&update).expect("bar state serializes");
            self.broadcast_json(EventType::BarStateUpdate, &json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(config: &str) -> BarConfig {
        let result = ri3_config::config::Config::from_str(config, "<test>");
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        result.config.bars.into_iter().next().unwrap()
    }

    #[test]
    fn dumps_like_i3() {
        let b = bar("font pango:DejaVu Sans 10\nbar {\n  position top\n  status_command i3status\n  bindsym button4 nop\n  padding 2 4\n  colors {\n    background #000000\n    focused_workspace #4c7899 #285577 #FFFFFF\n    urgent_workspace #ffffff #900000\n  }\n}\n");
        let json = serde_json::to_string(&bar_reply(&b)).unwrap();
        assert_eq!(
            json,
            r##"{"id":"bar-0","tray_padding":2,"mode":"dock","hidden_state":"hide","modifier":64,"bindings":[{"input_code":4,"command":"nop","release":false}],"position":"top","status_command":"i3status","font":"pango:DejaVu Sans 10","padding":{"x":4,"y":2,"width":4,"height":2},"workspace_buttons":true,"workspace_min_width":0,"strip_workspace_numbers":false,"strip_workspace_name":false,"binding_mode_indicator":true,"verbose":false,"colors":{"background":"#000000","focused_workspace_border":"#4c7899","focused_workspace_bg":"#285577","focused_workspace_text":"#ffffff","urgent_workspace_bg":"#900000","urgent_workspace_text":"#ffffff"}}"##
        );
        let back: reply::BarConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, bar_reply(&b));
    }

    #[test]
    fn starts_bars_like_i3() {
        let socket = Path::new("/run/ri3/ipc.sock");
        let mut b = bar("bar {\n  id main\n}\n");
        assert_eq!(bar_command_line(&b, "ri3-bar", socket), r#"exec ri3-bar  --bar_id=main --socket="/run/ri3/ipc.sock""#);
        b.verbose = true;
        b.i3bar_command = Some("i3bar -t".into());
        assert_eq!(bar_command_line(&b, "ri3-bar", socket), r#"ri3-bar -t -V --bar_id=main --socket="/run/ri3/ipc.sock""#);
        b.i3bar_command = Some("exec i3bar".into());
        assert!(bar_command_line(&b, "ri3-bar", socket).starts_with("exec ri3-bar -V"));
        b.i3bar_command = Some("i3bar-wrapper".into());
        assert!(bar_command_line(&b, "ri3-bar", socket).starts_with("i3bar-wrapper -V"));
    }
}
