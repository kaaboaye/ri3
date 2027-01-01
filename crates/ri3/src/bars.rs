//! i3bar support in the compositor: `GET_BAR_CONFIG` and `barconfig_update` in i3's format, the `bar mode` and
//! `bar hidden_state` commands, sway's `bar_state_update` event for `hide` mode bars, and the bar processes.
//!
//! Like i3 starts i3bar, ri3 starts `<i3bar_command or ri3-bar> --bar_id=<id> --socket="<ipc socket>"` for every
//! `bar {}` block, at startup and on reload (after stopping the previous ones). `i3bar` itself is X11-only, so an
//! `i3bar_command` naming it runs `ri3-bar` instead.
//!
//! Unlike i3, ri3 starts a bar again that ended by itself with an error or was killed by something other than a request
//! to end (`TERM`, `INT`, `HUP`): ri3 restarts many times a day with the bar going on, and without it the desktop has
//! no workspaces, clock or tray until the next restart. At most every [`RESTART_EVERY`], and not after
//! [`MAX_ENDS`] ends within [`ENDS_WINDOW`]: then the user is told.

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::Child;
use std::time::{Duration, Instant};

use ri3_config::command::{BarHiddenStateChange, BarModeChange, Command as I3Command};
use ri3_config::config::{BarColorClass, BarConfig, BarHiddenState, BarMode, BarPosition, Color};
use ri3_ipc::{EventType, reply};
use serde::{Deserialize, Serialize};
use smithay::input::keyboard::ModifiersState;
use smithay::reexports::calloop::channel;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, Mode, PostAction};
use smithay::reexports::rustix::process::{Pid, PidfdFlags, Signal, kill_process_group, pidfd_open};

use crate::stand_ins::find_program;
use crate::state::Ri3;

/// A bar that ended by itself is started again at most this often.
const RESTART_EVERY: Duration = Duration::from_secs(5);
/// After this many ends of one bar within [`ENDS_WINDOW`], it stays ended until a reload or restart.
const MAX_ENDS: usize = 3;
const ENDS_WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Bars {
    /// Running bar processes, each the leader of its own process group (with its status command).
    processes: Vec<Bar>,
    /// Bars the previous ri3 started.
    inherited: Vec<SavedBar>,
    /// Ids of `hide` mode bars whose modifier is held.
    shown_by_modifier: Vec<String>,
    /// When bars that were not stopped by ri3 ended, by their id.
    ends: Vec<(String, Instant)>,
    /// Bars of this ri3's socket that it does not know of are looked for once the desktop is back after a restart.
    unknown_unchecked: bool,
}

impl Bars {
    /// Whether the `hide` mode bar `id` is shown because its modifier is held.
    pub fn is_shown_by_modifier(&self, id: &str) -> bool {
        self.shown_by_modifier.iter().any(|shown| shown == id)
    }

    pub fn saved_refs(&self) -> Vec<SavedBarRef<'_>> {
        self.processes
            .iter()
            .filter(|bar| bar.is_ri3_bar)
            .map(|bar| SavedBarRef { pid: bar.pid.as_raw_nonzero().get(), config: &bar.config })
            .collect()
    }

    fn collect_saved(&mut self, verify: bool, mut check: impl FnMut(Pid) -> bool) -> Vec<SavedBarRef<'_>> {
        if verify {
            for bar in &mut self.processes {
                bar.is_ri3_bar = check(bar.pid);
            }
        }
        self.saved_refs()
    }
}

struct Bar {
    /// Of its `bar {}` block.
    id: String,
    pid: Pid,
    /// When this ri3 started it, or took it over.
    since: Instant,
    /// Not for bars the previous ri3 started: they are not ri3's to wait for.
    child: Option<Child>,
    /// Its config as JSON, as it got it.
    config: String,
    /// Cached result of `runs_ri3_bar || starts_ri3_bar` from the last verified save, so routine saves avoid `/proc`.
    is_ri3_bar: bool,
}

/// A bar that goes on when ri3 restarts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedBar {
    pid: i32,
    config: String,
}

/// Borrowed view of [`SavedBar`] for direct serialization without cloning the JSON config string.
#[derive(Debug, Clone, Serialize)]
pub struct SavedBarRef<'a> {
    pid: i32,
    config: &'a str,
}

/// The command line of a process, its arguments separated by null bytes.
fn command_line(pid: Pid) -> String {
    let text = std::fs::read(format!("/proc/{}/cmdline", pid.as_raw_nonzero())).unwrap_or_default();
    String::from_utf8_lossy(&text).into_owned()
}

/// Whether a process number still belongs to a ri3-bar, in any version. It calls itself `i3bar`, but not yet in the
/// moment after its start, when it may even still be the shell that starts it.
fn is_ri3_bar(pid: Pid) -> bool {
    std::fs::read_to_string(format!("/proc/{}/comm", pid.as_raw_nonzero())).is_ok_and(|name| name.trim() == "i3bar")
        || command_line(pid).contains("ri3-bar")
}

/// The running ri3-bars of the ri3 with this IPC socket, but `ended` ones. Goes through every process: 6 to 20 ms with
/// the developer's 600, over 100 ms while agents' tests run (reading a command line waits for that process's memory map,
/// up to 48 ms each was seen), 2 ms in the VM. A thread of its own does it, so that the event loop goes on meanwhile,
/// and when it takes long, the log says which processes held it up.
fn running_bars(socket: &str, ended: &[Pid]) -> Vec<Pid> {
    let started = Instant::now();
    let processes = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let pids = processes.filter_map(|entry| Pid::from_raw(entry.file_name().to_str()?.parse().ok()?));
    let (mut found, mut count, mut slowest) = (Vec::new(), 0, Vec::<(Duration, Pid)>::new());
    for pid in pids {
        let looked = Instant::now();
        // Not `ri3-bar.config` in an editor: the socket is in no other command line.
        if is_ri3_bar(pid) && command_line(pid).contains(socket) && !ended.contains(&pid) {
            found.push(pid);
        }
        count += 1;
        slowest.push((looked.elapsed(), pid));
        slowest.sort_unstable_by_key(|(took, _)| std::cmp::Reverse(*took));
        slowest.truncate(3);
    }
    let took = started.elapsed();
    if took > crate::stall::LONG {
        let name = |pid: Pid| std::fs::read_to_string(format!("/proc/{}/comm", pid.as_raw_nonzero())).unwrap_or_default();
        let slowest: Vec<String> =
            slowest.iter().map(|(took, pid)| format!("{} {} {took:.1?}", pid.as_raw_nonzero(), name(*pid).trim())).collect();
        tracing::info!(?took, processes = count, slowest = %slowest.join(", "), "looking for stray bars took long");
    }
    found
}

/// Whether a process runs this version of ri3-bar, which waits for the next ri3. Other bars end with ri3.
fn runs_ri3_bar(pid: Pid) -> bool {
    let program = std::fs::read_link(format!("/proc/{}/exe", pid.as_raw_nonzero()));
    // For a program that was replaced, Linux adds ` (deleted)`.
    program.is_ok_and(|program| find_program("ri3-bar").and_then(|p| p.canonicalize().ok()).is_some_and(|p| p == program))
}

/// Whether a process is the shell that is about to run this version of ri3-bar: ri3 saves what it knows right after it
/// started its bars, and may end before the next save.
fn starts_ri3_bar(pid: Pid) -> bool {
    find_program("ri3-bar").is_some_and(|program| command_line(pid).contains(&*program.to_string_lossy()))
}

fn config_text(bar: &BarConfig) -> String {
    serde_json::to_string(&bar_reply(bar)).expect("bar config serializes")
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
        ri3_controls: false,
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

/// `s` as one word for the shell.
pub fn shell_quote(s: &str) -> String {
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
    /// The bar's config as i3 gives it, and whether it has ri3's controls.
    fn bar_reply(&self, bar: &BarConfig) -> reply::BarConfig {
        reply::BarConfig { ri3_controls: self.config.config.system_controls, ..bar_reply(bar) }
    }

    /// The `GET_BAR_CONFIG` reply: all bar ids, or one bar's config (`{"id": null}` if there is no such bar).
    pub fn bar_config_reply(&self, id: &str) -> Vec<u8> {
        let bars = &self.config.config.bars;
        // Serialized from the struct, which keeps i3's key order.
        let json = if id.is_empty() {
            serde_json::to_vec(&bars.iter().map(|b| &b.id).collect::<Vec<_>>())
        } else {
            match bars.iter().find(|b| b.id == id) {
                Some(bar) => serde_json::to_vec(&self.bar_reply(bar)),
                None => serde_json::to_vec(&serde_json::json!({ "id": null })),
            }
        };
        json.expect("bar config serializes")
    }

    fn broadcast_bar_config(&mut self, index: usize) {
        if !self.ipc_clients.has_subscribers(EventType::BarconfigUpdate) {
            return;
        }
        let json = serde_json::to_vec(&self.bar_reply(&self.config.config.bars[index])).expect("bar config serializes");
        self.broadcast_json(EventType::BarconfigUpdate, &json);
    }

    /// Bars that go on without this ri3. When `verify` is true (startup and restart), checks `/proc` and caches
    /// the result in `Bar::is_ri3_bar`; routine saves reuse that cached result without reading `/proc`.
    pub fn bars_to_save(&mut self, verify: bool) -> Vec<SavedBarRef<'_>> {
        self.bars.collect_saved(verify, |pid| runs_ri3_bar(pid) || starts_ri3_bar(pid))
    }

    /// Bars the previous ri3 left.
    pub fn inherit_bars(&mut self, bars: Vec<SavedBar>) {
        self.bars.inherited = bars;
    }

    /// Starts one bar process per `bar {}` block. One that is there already goes on, unless its config or ri3-bar itself
    /// changed.
    pub fn start_bars(&mut self) {
        let mut inherited = std::mem::take(&mut self.bars.inherited);
        inherited.retain(|bar| Pid::from_raw(bar.pid).is_some_and(is_ri3_bar));
        let program = find_program("ri3-bar").map_or("ri3-bar".into(), |p| shell_quote(&p.display().to_string()));
        let mut spawned = false;
        for bar in &self.config.config.bars.clone() {
            let config = config_text(bar);
            let same = inherited.iter().position(|b| b.config == config && Pid::from_raw(b.pid).is_some_and(runs_ri3_bar));
            if let Some(pid) = same.and_then(|i| Pid::from_raw(inherited.swap_remove(i).pid)) {
                tracing::info!(id = %bar.id, "the bar goes on");
                let id = bar.id.clone();
                self.watch_bar(Bar { id, pid, since: Instant::now(), child: None, config, is_ri3_bar: true });
                continue;
            }
            spawned = true;
            self.spawn_bar(bar, &program);
        }
        let strays: Vec<Pid> = inherited.iter().filter_map(|bar| Pid::from_raw(bar.pid)).collect();
        // The previous ri3 saved its bars as it left, so there are none it did not know of. Looking for them goes through
        // every process (see `running_bars`), which waits until the desktop is back.
        let planned = self.keeper.as_ref().is_some_and(|k| k.waits);
        if planned && self.handover.is_some() && !spawned && strays.is_empty() {
            self.bars.unknown_unchecked = true;
            return;
        }
        self.end_stray_bars(strays);
    }

    /// Ends bars of this ri3's socket that it does not run, and saves the ones it does.
    fn end_stray_bars(&mut self, strays: Vec<Pid>) {
        for pid in &strays {
            let _ = kill_process_group(*pid, Signal::TERM);
        }
        if self.keeper.is_some() {
            // After several crashes ri3 starts without knowing anything, and a ri3 that crashed right after starting a bar
            // may not have saved it.
            self.look_for_unknown_bars(strays);
        }
        // So the next ri3 knows about them in any case.
        self.save();
    }

    /// Ends the running ri3-bars of this ri3's socket that it does not know of, but `ended` ones, once a thread of their
    /// own found them (see [`running_bars`]).
    fn look_for_unknown_bars(&mut self, ended: Vec<Pid>) {
        let socket = self.ipc_socket.display().to_string();
        let (found, bars) = channel::channel();
        let inserted = self.loop_handle.insert_source(bars, |event, _, state| {
            if let channel::Event::Msg(bars) = event {
                state.end_unknown_bars(bars);
            }
        });
        let Ok(token) = inserted else { return self.end_unknown_bars(running_bars(&socket, &ended)) };
        let looking = std::thread::Builder::new().name("ri3-bars".into());
        let (socket_there, ended_there) = (socket.clone(), ended.clone());
        if looking.spawn(move || drop(found.send(running_bars(&socket_there, &ended_there)))).is_err() {
            self.loop_handle.remove(token);
            self.end_unknown_bars(running_bars(&socket, &ended));
        }
    }

    /// Ends the bars [`running_bars`] found, unless this ri3 started or took them over meanwhile.
    fn end_unknown_bars(&mut self, bars: Vec<Pid>) {
        let socket = self.ipc_socket.display().to_string();
        for pid in bars {
            let known = self.bars.processes.iter().any(|bar| bar.pid == pid);
            // A process number that came free and was taken again is no bar of this ri3.
            if known || !is_ri3_bar(pid) || !command_line(pid).contains(&socket) {
                continue;
            }
            tracing::info!(pid = pid.as_raw_nonzero().get(), "ending a bar of this ri3 that it does not know of");
            let _ = kill_process_group(pid, Signal::TERM);
        }
    }

    /// After a restart, once the desktop is back: see [`Ri3::start_bars`].
    pub fn look_for_stray_bars(&mut self) {
        let _step = crate::stall::step("looking for stray bars");
        if std::mem::take(&mut self.bars.unknown_unchecked) {
            self.end_stray_bars(Vec::new());
        }
    }

    /// Starts the process of one `bar {}` block.
    fn spawn_bar(&mut self, bar: &BarConfig, program: &str) {
        let line = bar_command_line(bar, program, &self.ipc_socket);
        tracing::info!(command = %line, "starting bar");
        let mut cmd = self.session_command(&line);
        // Own process group, so stopping the bar also stops its status command.
        cmd.process_group(0);
        match cmd.spawn() {
            Ok(child) => {
                let (id, pid, config) = (bar.id.clone(), Pid::from_child(&child), config_text(bar));
                self.watch_bar(Bar { id, pid, since: Instant::now(), child: Some(child), config, is_ri3_bar: false });
            }
            Err(err) => tracing::warn!(?err, command = %line, "failed to start bar"),
        }
    }

    /// Keeps a bar process and notices when it ends.
    fn watch_bar(&mut self, bar: Bar) {
        let (pid, since) = (bar.pid, bar.since);
        self.bars.processes.push(bar);
        let Ok(process) = pidfd_open(pid, PidfdFlags::NONBLOCK) else { return };
        let watch = self.loop_handle.insert_source(Generic::new(process, Interest::READ, Mode::OneShot), move |_, _, state| {
            state.bar_ended(pid, since);
            Ok(PostAction::Remove)
        });
        if let Err(err) = watch {
            tracing::warn!(%err, "cannot watch the bar process");
        }
    }

    /// A bar process ended. One that ri3 stopped is gone from its list already (and a later one may have its number).
    fn bar_ended(&mut self, pid: Pid, since: Instant) {
        let Some(i) = self.bars.processes.iter().position(|bar| bar.pid == pid && bar.since == since) else { return };
        let mut bar = self.bars.processes.remove(i);
        // Only ri3's own children tell how they ended; ri3-bar ends with 0 only when asked to.
        let status = bar.child.as_mut().and_then(|child| child.wait().ok());
        let asked = status.is_some_and(|s| s.success() || matches!(s.signal(), Some(libc::SIGTERM | libc::SIGINT | libc::SIGHUP)));
        if asked {
            tracing::info!(id = %bar.id, ?status, "the bar ended");
            return;
        }
        let now = Instant::now();
        self.bars.ends.retain(|(_, at)| now.duration_since(*at) < ENDS_WINDOW);
        self.bars.ends.push((bar.id.clone(), now));
        if self.bars.ends.iter().filter(|(id, _)| *id == bar.id).count() >= MAX_ENDS {
            tracing::error!(id = %bar.id, ?status, "the bar keeps ending, it is not started again");
            self.show_message("The bar keeps ending, so it is not started again until ri3 reloads or restarts. Its log says why.");
            return;
        }
        let wait = (bar.since + RESTART_EVERY).saturating_duration_since(now);
        tracing::warn!(id = %bar.id, ?status, ?wait, "the bar ended unexpectedly, starting it again");
        let id = bar.id;
        let timer = self.loop_handle.insert_source(Timer::from_duration(wait), move |_, _, state| {
            state.start_bar_again(&id);
            TimeoutAction::Drop
        });
        if let Err(err) = timer {
            tracing::warn!(%err, "cannot start the bar again");
        }
    }

    /// Starts a bar that ended again, unless a reload took it away or started it meanwhile.
    fn start_bar_again(&mut self, id: &str) {
        if self.bars.processes.iter().any(|bar| bar.id == id) {
            return;
        }
        let Some(bar) = self.config.config.bars.iter().find(|bar| bar.id == id).cloned() else { return };
        let program = find_program("ri3-bar").map_or("ri3-bar".into(), |p| shell_quote(&p.display().to_string()));
        self.spawn_bar(&bar, &program);
        // So the next ri3 knows about it.
        self.save();
    }

    /// Before a restart: stops the bars that would end with ri3 anyway.
    pub fn stop_foreign_bars(&mut self) {
        let mut lasting = std::mem::take(&mut self.bars.processes);
        self.bars.processes = lasting.extract_if(.., |bar| !runs_ri3_bar(bar.pid)).collect();
        self.stop_bars();
    }

    /// Stops the bar processes and their status commands.
    pub fn stop_bars(&mut self) {
        for bar in self.bars.processes.drain(..) {
            match bar.child {
                Some(mut child) => {
                    if let Ok(None) = child.try_wait() {
                        let _ = kill_process_group(bar.pid, Signal::TERM);
                    }
                    drop(std::thread::spawn(move || child.wait()));
                }
                None if is_ri3_bar(bar.pid) => {
                    let _ = kill_process_group(bar.pid, Signal::TERM);
                }
                None => {}
            }
        }
        self.bars.shown_by_modifier.clear();
    }

    /// After a reload: replaces the bar processes and announces each bar's config, like i3.
    pub fn restart_bars(&mut self) {
        self.stop_bars();
        // Bars that kept ending get another chance.
        self.bars.ends.clear();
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
            I3Command::BarControls { action, bar_id } => self.bar_controls_command(*action, bar_id.as_deref()),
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
                updates.push(reply::BarStateUpdate { id: bar.id.clone(), visible_by_modifier: visible, controls: None });
            }
        }
        if !updates.is_empty() && self.ipc_clients.has_subscribers(EventType::BarStateUpdate) {
            for update in updates {
                let json = serde_json::to_vec(&update).expect("bar state serializes");
                self.broadcast_json(EventType::BarStateUpdate, &json);
            }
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

    #[test]
    fn routine_saves_reuse_verified_ri3_bar_status() {
        let mut bars = Bars::default();
        let bar = |pid, config: &str| Bar {
            id: "bar-0".into(),
            pid: Pid::from_raw(pid).unwrap(),
            since: Instant::now(),
            child: None,
            config: config.into(),
            is_ri3_bar: false,
        };
        bars.processes.push(bar(10, "a"));
        bars.processes.push(bar(20, "b"));

        let mut probes = 0;
        let saved = bars.collect_saved(true, |pid| {
            probes += 1;
            pid.as_raw_nonzero().get() == 10
        });
        assert_eq!(probes, 2);
        assert_eq!(saved.iter().map(|b| b.pid).collect::<Vec<_>>(), vec![10]);

        // Routine save reuses the cached verification result without probing again.
        let saved = bars.collect_saved(false, |_| {
            probes += 1;
            false
        });
        assert_eq!(probes, 2);
        assert_eq!(saved.iter().map(|b| b.pid).collect::<Vec<_>>(), vec![10]);
    }

    #[test]
    fn running_bars_are_found_by_their_socket() {
        let socket = format!("/tmp/ri3-test-{}/ipc-socket", std::process::id());
        // A process whose command line looks like a bar's, as a crashed ri3 may have left one.
        let mut bar = std::process::Command::new("sleep")
            .arg0(format!("ri3-bar --bar_id=bar-0 --socket={socket}"))
            .arg("30")
            .spawn()
            .unwrap();
        let pid = Pid::from_child(&bar);
        let found = running_bars(&socket, &[]);
        let not_ended = running_bars(&socket, &[pid]);
        let other = running_bars("/tmp/another-ri3/ipc-socket", &[]);
        let _ = bar.kill();
        let _ = bar.wait();
        assert_eq!(found, vec![pid]);
        assert!(not_ended.is_empty());
        assert!(!other.contains(&pid));
    }
}
