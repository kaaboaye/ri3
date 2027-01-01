//! The bar's state and behaviour, ported from i3bar: config, workspaces and binding mode from IPC, the status
//! command, when the bar is shown, and what clicks do.

use std::path::PathBuf;
use std::process::ChildStdout;
use std::time::Duration;

use ri3_bar::paint::Font;
use ri3_ipc::reply::{self, BarConfig, BarHiddenState, BarMode};
use ri3_ipc::{EventType, MessageType};
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use wayland_client::Connection;

use crate::clipboard::Clipboard;
use crate::config::{ButtonColors, Colors, workspace_label};
use crate::controls::Controls;
use crate::draw::{self, Label};
use crate::ipc::{Events, Ipc};
use crate::layout::{self, BarLayout, Hit};
use crate::popup::OpenMenu;
use crate::protocol::{Block, Click, Update};
use crate::status::{self, Status};
use crate::tray_icons::TrayIcons;
use crate::wayland::Wl;

/// How often to look for ri3 while it restarts.
const RETRY: Duration = Duration::from_millis(10);

pub struct App {
    pub loop_handle: LoopHandle<'static, App>,
    pub conn: Connection,
    /// Where to find ri3.
    socket: PathBuf,
    pub ipc: Ipc,
    /// ri3 is away, and looked for.
    reconnecting: bool,
    pub config: BarConfig,
    /// `-t`: honour the alpha of colors.
    pub transparency: bool,
    pub colors: Colors,
    pub font: Font,
    pub bar_height: i32,
    pub outputs: Vec<reply::Output>,
    pub workspaces: Vec<reply::Workspace>,
    /// The binding mode unless it is `default`, and whether its name is pango markup.
    pub binding_mode: Option<(String, bool)>,
    /// A `hide` mode bar whose modifier is held.
    pub visible_by_modifier: bool,
    pub blocks: Vec<Block>,
    status: Option<Status>,
    status_source: Option<RegistrationToken>,
    pub tray: TrayIcons,
    /// The tray menu on the screen.
    pub menu: Option<OpenMenu>,
    /// Sound, network and the rest.
    pub controls: Controls,
    pub clipboard: Clipboard,
    pub wl: Wl,
    pub exit: bool,
}

impl App {
    #[expect(clippy::too_many_arguments, reason = "built once in main")]
    pub fn new(
        loop_handle: LoopHandle<'static, App>,
        conn: Connection,
        socket: PathBuf,
        ipc: Ipc,
        config: BarConfig,
        transparency: bool,
        wl: Wl,
        clipboard: Clipboard,
        outputs: Vec<reply::Output>,
        workspaces: Vec<reply::Workspace>,
    ) -> App {
        App {
            loop_handle,
            conn,
            socket,
            ipc,
            reconnecting: false,
            colors: Colors::new(&config.colors, transparency),
            font: Font::new(config.font.as_deref()),
            config,
            transparency,
            bar_height: 0,
            outputs,
            workspaces,
            binding_mode: None,
            visible_by_modifier: false,
            blocks: Vec::new(),
            status: None,
            status_source: None,
            tray: TrayIcons::default(),
            menu: None,
            controls: Controls::default(),
            clipboard,
            wl,
            exit: false,
        }
    }

    /// Takes a new config (at start and on `barconfig_update`): colors, font, size, surfaces, status command.
    pub fn apply_config(&mut self, config: BarConfig) {
        let restart_status = self.status.is_none() || config.status_command != self.config.status_command;
        self.config = config;
        self.colors = Colors::new(&self.config.colors, self.transparency);
        self.font = Font::new(self.config.font.as_deref());
        let p = self.config.padding;
        let padding_set = p.x != 0 || p.y != 0 || p.width != 0 || p.height != 0;
        self.bar_height = layout::bar_height(self.font.height, self.config.bar_height, p.y, p.height, padding_set);
        if restart_status {
            self.start_status();
        }
        self.update_controls();
        self.update_surfaces();
        self.redraw();
    }

    /// Whether the bar is shown, i3bar's rules for `mode` and `hidden_state`.
    pub fn visible(&self) -> bool {
        match self.config.mode {
            BarMode::Dock => true,
            BarMode::Invisible => false,
            BarMode::Hide => {
                self.config.hidden_state == BarHiddenState::Show
                    || self.visible_by_modifier
                    || self.menu.is_some()
                    || self.controls.panel.is_some()
                    || self.workspaces.iter().any(|w| w.urgent)
                    || self.blocks.iter().any(|b| b.urgent)
                    || (self.binding_mode.is_some() && self.config.binding_mode_indicator)
            }
        }
    }

    /// Whether the bar belongs on `output` (`output` directives; none means all).
    pub fn on_output(&self, output: &reply::Output) -> bool {
        self.config.outputs.is_empty()
            || self.config.outputs.iter().any(|o| {
                o.eq_ignore_ascii_case(&output.name)
                    || (o.eq_ignore_ascii_case("primary") && output.primary)
                    || (o.eq_ignore_ascii_case("nonprimary") && !output.primary)
            })
    }

    // ----- IPC -----

    pub fn refresh_outputs(&mut self) {
        match self.ipc.request_json(MessageType::GetOutputs, b"") {
            Ok(outputs) => self.outputs = outputs,
            Err(err) => self.lost_ipc(&err),
        }
    }

    pub fn refresh_workspaces(&mut self) {
        match self.ipc.request_json(MessageType::GetWorkspaces, b"") {
            Ok(workspaces) => self.workspaces = workspaces,
            Err(err) => self.lost_ipc(&err),
        }
    }

    fn lost_ipc(&mut self, err: &std::io::Error) {
        if !self.reconnecting {
            eprintln!("ri3-bar: lost the IPC connection: {err}");
            self.reconnect();
        }
    }

    /// Handles ri3's events from now on.
    pub fn watch_events(&mut self, mut events: Events) -> std::io::Result<()> {
        let stream = events.stream.try_clone()?;
        let source = Generic::new(stream, Interest::READ, Mode::Level);
        let watch = self.loop_handle.insert_source(source, move |_, _, app| match events.read() {
            Some(messages) => {
                for (event_type, payload) in messages {
                    app.event(event_type, &payload);
                }
                Ok(PostAction::Continue)
            }
            None => {
                app.reconnect();
                Ok(PostAction::Remove)
            }
        });
        watch.map(drop).map_err(|err| std::io::Error::other(err.to_string()))
    }

    /// ri3 restarts: waits for the next one. The bar stays on the screen meanwhile, with its status line and tray. When
    /// ri3 exits it stops the bar, and without ri3 there is no Wayland connection either, which ends the bar too.
    fn reconnect(&mut self) {
        if std::mem::replace(&mut self.reconnecting, true) {
            return;
        }
        let retry = self.loop_handle.insert_source(Timer::from_duration(RETRY), |_, _, app| {
            let connected = Ipc::connect(&app.socket).and_then(|ipc| Ok((ipc, Events::connect(&app.socket)?)));
            let Ok((ipc, events)) = connected else { return TimeoutAction::ToDuration(RETRY) };
            app.ipc = ipc;
            app.reconnecting = false;
            if app.watch_events(events).is_err() {
                app.exit = true;
            }
            app.catch_up();
            TimeoutAction::Drop
        });
        self.exit |= retry.is_err();
    }

    /// Takes over the state of a ri3 that started after the bar.
    fn catch_up(&mut self) {
        self.visible_by_modifier = false;
        self.refresh_outputs();
        self.refresh_workspaces();
        // `bar mode` may have changed it since ri3 read its config.
        if let Ok(config) = self.ipc.request_json::<BarConfig>(MessageType::GetBarConfig, self.config.id.as_bytes())
            && config != self.config
        {
            self.apply_config(config);
        }
        self.fetch_desktop();
        match self.ipc.request_json(MessageType::GetBindingState, b"") {
            Ok(mode) => self.set_binding_mode(mode),
            Err(err) => self.lost_ipc(&err),
        }
        self.update_surfaces();
        self.redraw();
    }

    pub fn set_binding_mode(&mut self, mode: reply::BindingState) {
        self.binding_mode = (mode.name != "default" && !mode.name.is_empty()).then_some((mode.name, false));
    }

    /// Handles an IPC event.
    pub fn event(&mut self, event_type: u32, payload: &[u8]) {
        let is = |e: EventType| event_type == e as u32;
        if is(EventType::Workspace) {
            self.refresh_workspaces();
        } else if is(EventType::Output) {
            self.refresh_outputs();
        } else if is(EventType::Mode) {
            let event: serde_json::Value = serde_json::from_slice(payload).unwrap_or_default();
            let name = event["change"].as_str().unwrap_or("default");
            self.binding_mode =
                (name != "default").then(|| (name.to_string(), event["pango_markup"].as_bool().unwrap_or(false)));
        } else if is(EventType::BarconfigUpdate) {
            match serde_json::from_slice::<BarConfig>(payload) {
                Ok(config) if config.id == self.config.id => self.apply_config(config),
                Ok(_) => {}
                Err(err) => eprintln!("ri3-bar: bad barconfig_update: {err}"),
            }
        } else if is(EventType::BarStateUpdate) {
            let update: reply::BarStateUpdate = serde_json::from_slice(payload).unwrap_or_default();
            if update.id == self.config.id {
                self.visible_by_modifier = update.visible_by_modifier;
                if let Some(action) = update.controls {
                    return self.panel_command(action);
                }
            }
        } else if is(EventType::Ri3Desktop) {
            return self.desktop_changed(serde_json::from_slice(payload).unwrap_or_default());
        }
        self.update_surfaces();
        self.redraw();
    }

    // ----- the status command -----

    fn stop_status(&mut self) {
        if let Some(token) = self.status_source.take() {
            self.loop_handle.remove(token);
        }
        if let Some(mut status) = self.status.take() {
            status.kill();
        }
    }

    fn start_status(&mut self) {
        self.stop_status();
        self.blocks.clear();
        let Some(command) = self.config.status_command.clone() else { return };
        let (status, stdout) = match Status::spawn(&command) {
            Ok(s) => s,
            Err(err) => {
                self.blocks = status::error_blocks(&format!("status_command failed to start: {err}"));
                return;
            }
        };
        self.status = Some(status);
        let source = Generic::new(stdout, Interest::READ, Mode::Level);
        let token = self.loop_handle.insert_source(source, |_, stdout, app| {
            // Safety: the stdout is not replaced or dropped through this reference.
            let stdout: &mut ChildStdout = unsafe { stdout.get_mut() };
            Ok(app.status_output(stdout))
        });
        match token {
            Ok(token) => self.status_source = Some(token),
            Err(err) => eprintln!("ri3-bar: cannot watch the status command: {err}"),
        }
    }

    fn status_output(&mut self, stdout: &mut ChildStdout) -> PostAction {
        let Some(status) = &mut self.status else { return PostAction::Remove };
        match status.read(stdout) {
            Some(updates) => {
                if updates.is_empty() {
                    return PostAction::Continue;
                }
                for update in updates {
                    self.blocks = match update {
                        Update::Blocks(blocks) => blocks,
                        Update::Error(message) => status::error_blocks(&message),
                    };
                }
            }
            None => {
                // End of output: the command is exiting. Show why once it is gone.
                self.status_source = None;
                let timer = Timer::from_duration(Duration::from_millis(50));
                let _ = self.loop_handle.insert_source(timer, |_, _, app| {
                    let Some(status) = &mut app.status else { return TimeoutAction::Drop };
                    match status.try_wait() {
                        Some(exit) => {
                            app.status = None;
                            app.blocks = status::error_blocks(&status::exit_message(Some(exit)));
                            app.update_surfaces();
                            app.redraw();
                            TimeoutAction::Drop
                        }
                        None => TimeoutAction::ToDuration(Duration::from_millis(200)),
                    }
                });
                return PostAction::Remove;
            }
        }
        self.update_surfaces();
        self.redraw();
        PostAction::Continue
    }

    pub fn shutdown(&mut self) {
        self.drop_menu();
        self.controls.panel = None;
        self.stop_status();
    }

    // ----- drawing -----

    fn workspaces_on(&self, output: &str) -> Vec<&reply::Workspace> {
        self.workspaces.iter().filter(|w| w.output == output).collect()
    }

    /// Lays out and draws the bar of `output`.
    pub fn render(&self, output: &str, width: i32, height: i32, scale: f64) -> Result<(BarLayout, pangocairo::cairo::ImageSurface), pangocairo::cairo::Error> {
        self.font.set_scale(scale);
        let workspaces = if self.config.workspace_buttons { self.workspaces_on(output) } else { Vec::new() };
        let labels: Vec<String> = workspaces.iter().map(|w| workspace_label(&self.config, &w.name, w.num)).collect();
        let widths: Vec<i32> = labels.iter().map(|l| self.font.text_width(l, true)).collect();
        let mode = self.binding_mode.as_ref().filter(|_| self.config.binding_mode_indicator);
        let tray = if self.tray_output() == Some(output) { self.tray.icons() } else { Vec::new() };
        let symbols = self.controls.symbols(output);
        let symbol_widths: Vec<i32> = symbols.iter().map(|s| draw::symbol_width(s, &self.font)).collect();
        let input = layout::Input {
            bar_width: width,
            padding_left: self.config.padding.x,
            padding_right: self.config.padding.width,
            workspaces: &widths,
            mode: mode.map(|(name, markup)| self.font.text_width(name, *markup)),
            min_width: self.config.workspace_min_width as i32,
            blocks: &self.blocks,
            separator_symbol: self.config.separator_symbol.as_deref().map(|s| self.font.text_width(s, false)),
            tray_icons: tray.len(),
            tray_icon_size: self.tray_icon_size(),
            tray_padding: self.config.tray_padding as i32,
            controls: &symbol_widths,
        };
        let bar_layout = layout::layout(&input, &self.font);
        let c = &self.colors;
        let ws_colors = |w: &reply::Workspace| -> ButtonColors {
            if w.urgent {
                c.urgent_ws
            } else if w.visible && w.focused {
                c.focused_ws
            } else if w.visible {
                c.active_ws
            } else {
                c.inactive_ws
            }
        };
        let scene = draw::Scene {
            width,
            height,
            scale,
            focused: self.workspaces.iter().any(|w| w.focused && w.output == output),
            colors: c,
            font: &self.font,
            layout: &bar_layout,
            workspaces: labels
                .iter()
                .zip(&workspaces)
                .map(|(text, w)| Label { text, markup: true, colors: ws_colors(w) })
                .collect(),
            mode: mode.map(|(name, markup)| Label { text: name, markup: *markup, colors: c.binding_mode }),
            blocks: &self.blocks,
            separator_symbol: self.config.separator_symbol.as_deref(),
            tray,
            symbols: &symbols,
            icons: &self.controls.icons,
        };
        let image = draw::draw(&scene)?;
        Ok((bar_layout, image))
    }

    // ----- clicks -----

    /// A press or release of X11 `button` at `(x, y)` on bar number `bar`, handled like i3bar's
    /// `handle_button`.
    pub fn click(&mut self, bar: usize, x: f64, y: f64, button: u32, release: bool) {
        let (x, y) = (x as i32, y as i32);
        // Gone if it only stayed for a menu that this click closed.
        let Some(b) = self.wl.bars.get(bar) else { return };
        if x < self.config.padding.x {
            return;
        }
        let hit = b.layout.hit(x);
        let output = b.output.clone();
        let origin = (b.rect.x, b.rect.y);
        if let Hit::Tray(index) = hit {
            if !release {
                self.tray_click(bar, index, button, (x, y));
            }
            return;
        }
        if let Hit::Control(index) = hit {
            if !release {
                self.symbol_click(&output, index, button);
            }
            return;
        }

        // The status line belongs to the status command when it takes clicks.
        if let Some(status) = &mut self.status
            && status.wants_clicks()
            && matches!(hit, Hit::Block { .. } | Hit::Status)
        {
            if let (Hit::Block { index, relative_x, width }, false) = (hit, release) {
                let block = &self.blocks[index];
                status.click(&Click {
                    name: block.name.clone(),
                    instance: block.instance.clone(),
                    button,
                    // Wayland only tells the focused client about modifiers, and the bar never has the keyboard.
                    modifiers: Vec::new(),
                    x: origin.0 + x,
                    y: origin.1 + y,
                    relative_x,
                    relative_y: y,
                    output_x: x,
                    output_y: y,
                    width,
                    height: self.bar_height,
                });
            }
            return;
        }

        // `bindsym buttonN` in the bar block replaces the default action.
        if let Some(binding) = self.config.bindings.iter().find(|b| b.input_code == button && b.release == release) {
            let command = binding.command.clone();
            self.ipc.command(&command);
            return;
        }
        if release {
            return;
        }
        let workspaces = self.workspaces_on(&output);
        let current = workspaces.iter().position(|w| w.visible);
        let target = match (button, current) {
            (4 | 6, Some(cur)) if cur > 0 => cur - 1,
            (5 | 7, Some(cur)) if cur + 1 < workspaces.len() => cur + 1,
            (1, _) => match hit {
                Hit::Workspace(i) => i,
                // Elsewhere: focus this output's visible workspace.
                _ => match workspaces.iter().position(|w| w.visible && !w.focused) {
                    Some(i) => i,
                    None => return,
                },
            },
            _ => return,
        };
        let command = format!("[con_id={}] focus workspace", workspaces[target].id);
        self.ipc.command(&command);
    }
}
