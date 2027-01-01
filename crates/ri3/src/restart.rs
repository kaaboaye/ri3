//! Restarting without losing the apps, when ri3 runs under `ri3-session` (the `ri3-keeper` crate).
//!
//! The keeper holds the apps' connections. ri3 gets them one by one over the control socket and leaves its
//! layout in a file the keeper keeps: a little after every change, so also a crash loses nothing. The next ri3
//! loads the tree from there. As the apps' windows come back, they take their old places in it instead of being
//! managed as new ones.
//!
//! Windows are recognized by their app's connection, which keeps its number, and their position among that
//! app's windows: the keeper announces them again in the order they were made (see [`Place`]).

use std::any::Any;
use std::collections::HashMap;
use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use foldhash::fast::RandomState as FastHash;

use ri3_keeper::control::{self, ToCompositor, ToKeeper};
use ri3_keeper::state;
use ri3_tree::WindowId;
use serde::{Deserialize, Serialize};
use smithay::desktop::Window;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, Mode, PostAction};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_surface::{self, XdgSurface};
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1};
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::LayerSurfaceData;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgShellSurfaceUserData, XdgToplevelSurfaceData};

use crate::agent::sessions::SavedSession;
use crate::backend::Backend;
use crate::bars::{SavedBar, SavedBarRef};
use crate::environment::SharedEnv;
use crate::handover::{Handover, SavedArea};
use crate::app_shortcuts::SavedShortcuts;
use crate::state::{ClientState, Ri3};
use crate::timer::Alarm;
use crate::windows::Windows;

/// Minimum time between routine saves so a burst of layout changes (such as dragging a floating window
/// with a 1000 Hz mouse) does not serialize and write on every dispatch. Isolated changes still save
/// immediately; the final state of a burst saves once this interval elapses. Commands of the user are saved at once
/// (see [`Ri3::save_at_once`]).
const SAVE_INTERVAL: Duration = Duration::from_millis(100);
/// How long the focus has to stay where the pointer put it before that is saved: moving the pointer over windows saves
/// nothing on its way. A restart saves it anyway (see [`Ri3::leave`]); only a crash in between forgets it.
const POINTER_FOCUS_SAVE_DELAY: Duration = Duration::from_secs(1);

/// The next ri3 does not take over while a key or button is down, but waits no longer than this.
const KEYS_UP: Duration = Duration::from_secs(2);
const KEY_CHECK: Duration = Duration::from_millis(5);

/// How long after a restart windows may take to come back. Wayland apps have their connection back at once, but under
/// load or with a slow GPU some take a while to show their windows again (seen with Chromium, Thunderbird and GTK apps
/// on a 4K monitor). X11 windows appear one by one once the window manager runs. Until then their places stay empty.
const LATE_WINDOWS: Duration = Duration::from_secs(5);

pub struct Keeper {
    control: OwnedFd,
    state: File,
    /// The Wayland socket the keeper listens on.
    pub display: String,
    /// The X11 display, if the keeper runs Xwayland.
    pub x11_display: Option<u32>,
    /// What the user should know about this start.
    pub notice: Option<String>,
    /// Where the keeper gives access to the hardware, for the backend to take.
    pub seat: Option<OwnedFd>,
    /// The previous ri3 is still running.
    pub waits: bool,
    /// The keeper can start the next ri3 while this one runs.
    replaces: bool,
    /// See [`control::FORGETS_ENV`].
    forgets_outputs: bool,
    /// See [`control::TABLET_ENV`].
    pub tablet_farewells: bool,
    /// A monitor was disconnected since the keeper started.
    pub lost_output: bool,
    /// The next ri3 is getting ready.
    replacing: bool,
    /// A restart was asked for while another virtual terminal was active.
    when_back: bool,
    /// Windows of the previous ri3 that are not back yet.
    expected: Vec<SavedWindow>,
    save_pending: bool,
    /// What is pending is saved at the end of this turn, also right after another save.
    save_at_once: bool,
    last_save: Option<Instant>,
    save_alarm: Option<Alarm>,
    /// Reused across saves: 8-byte length prefix followed by the serialized JSON.
    save_buffer: Vec<u8>,
    /// Saves a focus the pointer moved once it stayed there for [`POINTER_FOCUS_SAVE_DELAY`] (see
    /// [`Ri3::save_focus_later`]); any save before that takes it along.
    focus_save_alarm: Option<Alarm>,
}

#[derive(Deserialize)]
struct Saved {
    tree: ri3_tree::SavedTree,
    windows: Vec<SavedWindow>,
    next_window: u64,
    /// Event serials go on from here: some clients (Chromium) expect them to grow.
    serial: u32,
    binding_mode: String,
    locked: bool,
    sessions: Vec<SavedSession>,
    #[serde(default)]
    env_before: SharedEnv,
    /// What bars leave to windows on each monitor.
    #[serde(default)]
    areas: HashMap<String, SavedArea>,
    #[serde(default)]
    pointer: Option<(f64, f64)>,
    #[serde(default)]
    bars: Vec<SavedBar>,
    /// Whether the monitors may keep the last picture, see [`crate::lock::Lock::allows_picture`].
    #[serde(default)]
    keep_picture: bool,
    /// Monitors that are turned off.
    #[serde(default)]
    off: Vec<String>,
    /// Whether NumLock and CapsLock are on.
    #[serde(default)]
    key_locks: Option<(bool, bool)>,
    /// See [`Keeper::lost_output`].
    #[serde(default)]
    lost_output: bool,
    #[serde(default)]
    app_shortcuts: SavedShortcuts,
    /// What clients changed about the monitors (wlr-output-management: kanshi, wlr-randr), as `output` lines: on real
    /// hardware the monitors stay as they were set across a restart, as under i3 with xrandr.
    #[serde(default)]
    output_changes: Vec<String>,
    #[serde(default)]
    desktop: crate::desktop::Desktop,
}

#[derive(Serialize)]
struct SavedRef<'a> {
    tree: ri3_tree::SavedTreeRef<'a>,
    windows: &'a [SavedWindowRef<'a>],
    next_window: u64,
    serial: u32,
    binding_mode: &'a str,
    locked: bool,
    sessions: Vec<SavedSession>,
    env_before: &'a SharedEnv,
    areas: HashMap<String, SavedArea>,
    pointer: Option<(f64, f64)>,
    bars: &'a [SavedBarRef<'a>],
    keep_picture: bool,
    off: Vec<String>,
    key_locks: Option<(bool, bool)>,
    lost_output: bool,
    app_shortcuts: SavedShortcuts,
    output_changes: Vec<String>,
    desktop: &'a crate::desktop::Desktop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedWindow {
    id: u64,
    place: Place,
    app_id: Option<String>,
    /// What the user decided about ri3's keys for it, see [`crate::shortcuts`].
    #[serde(default)]
    shortcuts: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
struct SavedWindowRef<'a> {
    id: u64,
    place: Place,
    app_id: Option<&'a str>,
    shortcuts: Option<bool>,
}

/// What a window is recognized by.
#[derive(Debug, Clone, Serialize, Deserialize)]
enum Place {
    /// The keeper's number for the app's connection, and the window's position among the app's windows: `order` among
    /// all it announced, in the order it did (see [`Windows::announced`]); `index` among those ri3 manages, in the order
    /// smithay has them. The keeper may make an app's toplevels again in another order than the app did (before
    /// 2026-12-18 it made the window with the last icon first), so `index` mixed up Chromium's windows. A ri3 from before
    /// then saved only `index`.
    Wayland {
        client: u64,
        index: usize,
        #[serde(default)]
        order: Option<usize>,
    },
    /// Xwayland keeps running, and so do its window ids.
    X11(u32),
}

impl Place {
    /// Whether the window found here is the one that was saved at `saved`.
    fn is(&self, saved: &Place) -> bool {
        match (self, saved) {
            (Place::Wayland { client, order: Some(order), .. }, Place::Wayland { client: c, order: Some(o), .. }) => {
                client == c && order == o
            }
            (Place::Wayland { client, index, .. }, Place::Wayland { client: c, index: i, order: None }) => client == c && index == i,
            (Place::X11(a), Place::X11(b)) => a == b,
            _ => false,
        }
    }
}

impl Keeper {
    /// The keeper this ri3 was started by, if any. Has to run before any thread is started.
    pub fn from_environment() -> Option<Keeper> {
        let take = |name: &str| {
            let value = std::env::var(name).ok();
            // Safety: there are no other threads yet. Apps must not see these.
            unsafe { std::env::remove_var(name) };
            value
        };
        let (socket, state, display) = (take(control::SOCKET_ENV), take(control::STATE_ENV), take(control::DISPLAY_ENV));
        let descriptor = |text: Option<String>| {
            let fd: i32 = text?.parse().ok()?;
            // Safety: the keeper opened it for us and nothing else here knows about it.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            smithay::reexports::rustix::io::fcntl_setfd(&fd, smithay::reexports::rustix::io::FdFlags::CLOEXEC).ok()?;
            Some(fd)
        };
        let seat = descriptor(take(control::SEAT_ENV));
        Some(Keeper {
            control: descriptor(socket)?,
            state: descriptor(state)?.into(),
            display: display?,
            x11_display: take(control::X11_ENV).and_then(|n| n.parse().ok()),
            notice: take(control::NOTICE_ENV),
            waits: take(control::WAIT_ENV).is_some(),
            replaces: seat.is_some(),
            forgets_outputs: take(control::FORGETS_ENV).is_some(),
            tablet_farewells: take(control::TABLET_ENV).is_some(),
            lost_output: false,
            seat,
            replacing: false,
            when_back: false,
            expected: Vec::new(),
            save_pending: false,
            save_at_once: false,
            last_save: None,
            save_alarm: None,
            save_buffer: Vec::new(),
            focus_save_alarm: None,
        })
    }

    /// Registers the keeper's reusable alarms on the event loop.
    pub fn init_timers(&mut self, loop_handle: &smithay::reexports::calloop::LoopHandle<'static, Ri3>) {
        self.save_alarm = Alarm::new(loop_handle, Ri3::on_save_timer);
        self.focus_save_alarm = Alarm::new(loop_handle, Ri3::save_soon);
    }

    /// Waits until the previous ri3 is gone.
    pub fn wait_for_turn(&self) -> Result<(), String> {
        self.tell(ToKeeper::Prepared);
        loop {
            match control::receive(&self.control) {
                Ok(Some((text, _))) if ToCompositor::decode(&text) == Some(ToCompositor::TakeOver) => return Ok(()),
                Ok(Some(_)) => {}
                _ => return Err("ri3-session is gone".into()),
            }
        }
    }

    pub fn watchdog_socket(&self) -> std::io::Result<OwnedFd> {
        self.control.try_clone()
    }

    fn tell(&self, message: ToKeeper) {
        if let Err(err) = control::send(&self.control, message.encode(), None) {
            tracing::warn!(%err, "cannot reach ri3-session");
        }
    }
}

impl Ri3 {
    /// Takes clients from the keeper from now on.
    pub fn listen_to_keeper(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let Some(keeper) = &self.keeper else { return Ok(()) };
        let control = keeper.control.try_clone()?;
        self.loop_handle.insert_source(Generic::new(control, Interest::READ, Mode::Level), |_, control, state| {
            match control::receive(&*control) {
                Ok(Some((text, socket))) => state.keeper_says(&text, socket),
                _ => {
                    // Without the keeper there are no clients anymore.
                    tracing::error!("ri3-session is gone, exiting");
                    state.loop_signal.stop();
                    return Ok(PostAction::Remove);
                }
            }
            Ok(PostAction::Continue)
        })?;
        keeper.tell(ToKeeper::Ready);
        // This version answers pings.
        keeper.tell(ToKeeper::Alive);
        if let Some(watchdog) = &self.watchdog {
            // Cover the rest of startup too, until the first before_sleep.
            watchdog.start_turn();
        }
        Ok(())
    }

    fn keeper_says(&mut self, text: &str, socket: Option<OwnedFd>) {
        let _step = crate::stall::step("a message from ri3-session");
        match (ToCompositor::decode(text), socket) {
            (Some(ToCompositor::Client { id, pid, sandbox }), Some(socket)) => {
                tracing::debug!(id, pid, ?sandbox, "client from ri3-session");
                let origin = match sandbox {
                    Some(sandbox) => crate::security::Origin::sandboxed(sandbox, &self.config.config),
                    None => crate::security::origin_of(u32::try_from(pid).ok(), &self.sessions.pids()),
                };
                let data = Arc::new(ClientState { keeper_id: Some(id), origin, ..ClientState::default() });
                if let Err(err) = self.display_handle.insert_client(UnixStream::from(socket), data) {
                    tracing::warn!(?err, "failed to add Wayland client");
                }
            }
            (Some(ToCompositor::Restored), _) => self.windows_are_back(),
            (Some(ToCompositor::Xwayland { directory }), _) => self.make_place_for_xwayland(&directory),
            (Some(ToCompositor::WindowManager), Some(socket)) => {
                if self.manage_xwayland(UnixStream::from(socket))
                    && let Some(keeper) = &self.keeper
                {
                    keeper.tell(ToKeeper::ManagesX11);
                }
            }
            (Some(ToCompositor::Leave), _) => self.leave_soon(),
            (Some(ToCompositor::Ping), _) => {
                if let Some(keeper) = &self.keeper {
                    keeper.tell(ToKeeper::Alive);
                }
            }
            (Some(ToCompositor::NoSuccessor), _) => {
                if let Some(keeper) = &mut self.keeper {
                    keeper.replacing = false;
                }
                self.show_message("The new version of ri3 does not start, so the running one goes on. Its log says why.");
            }
            _ => {}
        }
    }

    /// Loads what the previous ri3 left. Returns whether there was anything.
    pub fn restore(&mut self) -> bool {
        let Some(keeper) = &mut self.keeper else { return false };
        let Some(text) = state::read(&keeper.state) else { return false };
        let saved: Saved = match serde_json::from_str(&text) {
            Ok(saved) => saved,
            Err(err) => {
                tracing::warn!(%err, "cannot read the previous layout");
                return false;
            }
        };
        if let Err(err) = self.tree.restore_saved(saved.tree) {
            tracing::warn!(err, "cannot use the previous layout");
            return false;
        }
        tracing::info!(windows = saved.windows.len(), "continuing where the previous ri3 stopped");
        for window in &saved.windows {
            if let Some(allow) = window.shortcuts {
                self.shortcuts.decide(WindowId(window.id), allow);
            }
        }
        keeper.expected = saved.windows;
        self.windows.continue_after(saved.next_window);
        self.binding_mode = saved.binding_mode;
        // A bit further, as a crash loses the last ones.
        while u32::from(SERIAL_COUNTER.next_serial()) < saved.serial.saturating_add(10_000) {}
        self.lock.locked = saved.locked;
        self.desktop = saved.desktop;
        self.sessions.adopt(saved.sessions);
        self.env_before = saved.env_before;
        if let Some(keeper) = &mut self.keeper {
            keeper.lost_output |= saved.lost_output;
        }
        if let Some(position) = saved.pointer {
            self.seat.get_pointer().unwrap().set_location(position.into());
            self.tree.set_pointer_position(&ri3_tree::Owner::User, position.0.round() as i32, position.1.round() as i32);
        }
        if let Backend::Udev(udev) = &mut self.backend {
            udev.keep_pictures = saved.keep_picture;
        }
        self.inherit_bars(saved.bars);
        self.output_power.stay_off(saved.off);
        self.handover = Some(Handover::new(saved.areas, saved.key_locks));
        self.app_shortcuts.adopt(saved.app_shortcuts);
        let lines: String = saved.output_changes.iter().map(|line| format!("{line}\n")).collect();
        let loaded = ri3_config::Config::from_str(&lines, "<the previous ri3's output changes>");
        if let Some(problem) = loaded.errors.first() {
            tracing::warn!(%problem, "cannot read the previous ri3's output changes");
        }
        self.output_management.changes = loaded.config.outputs;
        true
    }

    /// All apps from before the restart are connected again.
    fn windows_are_back(&mut self) {
        self.manage_new_toplevels();
        self.clients_are_back();
        if let Some(keeper) = &self.keeper
            && !keeper.expected.is_empty()
        {
            let late: Vec<_> = keeper.expected.iter().map(|w| w.app_id.clone().unwrap_or_default()).collect();
            tracing::info!(?late, "waiting for windows that are not back yet");
        }
        let _ = self.loop_handle.insert_source(Timer::from_duration(LATE_WINDOWS), |_, _, state| {
            state.stop_expecting(|_| true);
            TimeoutAction::Drop
        });
    }

    /// Closes the containers of windows that did not come back.
    fn stop_expecting(&mut self, which: impl Fn(&Place) -> bool) {
        let Some(keeper) = &mut self.keeper else { return };
        for window in keeper.expected.extract_if(.., |w| which(&w.place)) {
            tracing::info!(app_id = ?window.app_id, "a window did not come back after the restart");
        }
        let expected: Vec<u64> = keeper.expected.iter().map(|w| w.id).collect();
        let windows = &self.windows;
        self.tree.close_missing(|id| windows.get(id).is_some() || expected.contains(&id.0));
        self.apply_layout();
    }

    /// The window's id from before the restart, if it is one that comes back.
    pub fn returning_window(&mut self, window: &Window, app_id: Option<&str>, title: Option<&str>) -> Option<WindowId> {
        if self.keeper.as_ref()?.expected.is_empty() {
            return None;
        }
        let place = self.place_of(window)?;
        let expected = &self.keeper.as_ref()?.expected;
        let by_place = expected.iter().position(|w| place.is(&w.place) && w.app_id.as_deref() == app_id);
        // A window the app hid while ri3 restarted is announced to the next ri3 only when it shows again, after the
        // others, and the restart after that brings it back in its place among them: the windows of an app trade places
        // (two dialogs, found by tests/fuzz/outputs.py). Where titles tell the app's windows apart, the title decides.
        let title_of = |w: &SavedWindow| {
            let con = self.tree.find_window(WindowId(w.id))?;
            self.tree.get(con).window.as_ref()?.title.clone()
        };
        let titled: Vec<usize> = match (&place, title) {
            (Place::Wayland { client, .. }, Some(title)) => (0..expected.len())
                .filter(|&i| {
                    let w = &expected[i];
                    matches!(w.place, Place::Wayland { client: c, .. } if c == *client)
                        && w.app_id.as_deref() == app_id
                        && title_of(w).as_deref() == Some(title)
                })
                .collect(),
            _ => Vec::new(),
        };
        let saved = match by_place {
            Some(i) if titled.is_empty() || titled.contains(&i) => Some(i),
            _ if titled.len() == 1 => Some(titled[0]),
            other => other,
        };
        let expected = &mut self.keeper.as_mut()?.expected;
        let Some(saved) = saved else {
            // Either a new window, or one that is not recognized: the log tells which, should a place stay empty.
            let waiting: Vec<_> = expected.iter().map(|w| (w.app_id.clone().unwrap_or_default(), w.place.clone())).collect();
            tracing::info!(?app_id, ?place, ?waiting, "a window that is not expected");
            return None;
        };
        let id = WindowId(expected.swap_remove(saved).id);
        tracing::info!(?app_id, ?place, "a window is back");
        self.tree.find_window(id).map(|_| id)
    }

    fn place_of(&self, window: &Window) -> Option<Place> {
        if let Some(x11) = window.x11_surface() {
            return Some(Place::X11(x11.window_id()));
        }
        let toplevel = window.toplevel()?;
        let client = toplevel.wl_surface().client()?;
        let id = client.get_data::<ClientState>()?.keeper_id?;
        let of_client = |t: &&ToplevelSurface| t.wl_surface().client().is_some_and(|c| c.id() == client.id());
        // For `index` only windows ri3 manages count, and this one.
        let managed = |t: &&ToplevelSurface| *t == toplevel || self.windows.id_by_surface(t.wl_surface()).is_some();
        let mut windows = self.xdg_shell_state.toplevel_surfaces().iter().filter(of_client).filter(managed);
        let index = windows.position(|t| t == toplevel)?;
        // Among the windows ri3 manages too: one the app took off the screen (a dialog it hides) comes back with the
        // keeper, but is not managed until it shows again, so counting it put the windows after it one place off, and
        // they came back as new windows (found by tests/fuzz/outputs.py).
        let order = self.windows.announced(toplevel).map(|mine| {
            let announced = self
                .xdg_shell_state
                .toplevel_surfaces()
                .iter()
                .filter(of_client)
                .filter(managed)
                .filter_map(|t| self.windows.announced(t));
            announced.filter(|other| *other < mine).count()
        });
        Some(Place::Wayland { client: id, index, order })
    }

    /// Whether a request is an app's answer to a size that was answered for it already: `ack_configure` with a serial
    /// no newer than the last one acknowledged. After a restart, a `ri3-session` from before 2026-12-18 answered the
    /// latest size of each window itself and then passed on the app's own answers to the earlier sizes, which smithay
    /// forgot with that answer. An answer smithay does not know is an error that ends the app: it ended Chromium when one
    /// of its windows got two sizes before another got its first. Such an answer changes nothing, so it is dropped.
    pub fn answers_an_answered_size(&self, client: &Client, resource: &dyn Any, request: &dyn Any) -> bool {
        let (serial, surface) = if let (Some(xdg), Some(xdg_surface::Request::AckConfigure { serial })) =
            (resource.downcast_ref::<XdgSurface>(), request.downcast_ref::<xdg_surface::Request>())
        {
            let is_it = |t: &&ToplevelSurface| t.xdg_toplevel().data::<XdgShellSurfaceUserData>().is_some_and(|d| d.xdg_surface() == xdg);
            (*serial, self.xdg_shell_state.toplevel_surfaces().iter().find(is_it).map(|t| t.wl_surface().clone()))
        } else if let (Some(shell), Some(zwlr_layer_surface_v1::Request::AckConfigure { serial })) =
            (resource.downcast_ref::<ZwlrLayerSurfaceV1>(), request.downcast_ref::<zwlr_layer_surface_v1::Request>())
        {
            (*serial, self.layer_shell.state.layer_surfaces().find(|l| l.shell_surface() == shell).map(|l| l.wl_surface().clone()))
        } else {
            return false;
        };
        if !client.get_data::<ClientState>().is_some_and(|c| c.keeper_id.is_some()) {
            return false;
        }
        let Some(surface) = surface else { return false };
        let last = with_states(&surface, |states| {
            let toplevel = states.data_map.get::<XdgToplevelSurfaceData>().map(|d| d.lock().unwrap().last_acked.as_ref().map(|c| c.serial));
            let layer = || states.data_map.get::<LayerSurfaceData>().map(|d| d.lock().unwrap().last_acked.as_ref().map(|c| c.serial));
            toplevel.or_else(layer).flatten()
        });
        let answered = last.is_some_and(|last| Serial::from(serial) <= last);
        if answered {
            tracing::info!(serial, "an app answered a size that was answered for it already");
        }
        answered
    }

    /// Something changed that the next ri3 should know. Written at the end of this event loop turn (after
    /// rendering), unless another save just ran within [`SAVE_INTERVAL`], in which case an alarm writes the
    /// final state once the interval elapses.
    pub fn save_soon(&mut self) {
        if let Some(keeper) = &mut self.keeper {
            keeper.save_pending = true;
        }
    }

    /// A command of the user's (a key binding, `i3-msg`, an agent's `i3_command`) changed something: saved at the end of
    /// this turn even if another save just ran, so that a crash a moment later does not lose it (a mark, a move). Only
    /// what keeps changing (a drag, what apps do) waits for [`SAVE_INTERVAL`]. Commands come at the pace of a person or a
    /// script, and switching workspaces ten times a second already saved each of them.
    pub fn save_at_once(&mut self) {
        if let Some(keeper) = &mut self.keeper {
            keeper.save_pending = true;
            keeper.save_at_once = true;
        }
    }

    /// The pointer moved the focus: saved once it stays there for [`POINTER_FOCUS_SAVE_DELAY`], not for every window
    /// the pointer crosses on its way.
    pub fn save_focus_later(&mut self) {
        if let Some(alarm) = self.keeper.as_ref().and_then(|k| k.focus_save_alarm.as_ref()) {
            alarm.set(&self.loop_handle, Instant::now() + POINTER_FOCUS_SAVE_DELAY);
        } else {
            self.save_soon();
        }
    }

    /// Writes pending state to the keeper's memory file, rate-limited to [`SAVE_INTERVAL`].
    pub fn save_if_needed(&mut self) {
        let Some(keeper) = &self.keeper else { return };
        if !keeper.save_pending {
            return;
        }
        let now = Instant::now();
        if !keeper.save_at_once
            && let Some(wait) = save_cooldown(keeper.last_save, now)
        {
            if let Some(alarm) = &keeper.save_alarm {
                alarm.set_earlier(&self.loop_handle, now + wait);
            }
            return;
        }
        self.save_state(false);
    }

    fn on_save_timer(&mut self) {
        if self.keeper.as_ref().is_some_and(|k| k.save_pending) {
            self.save_state(false);
            self.session_management.save_if_dirty();
        }
    }

    pub fn save(&mut self) {
        self.save_state(true);
    }

    fn save_state(&mut self, verify_bars: bool) {
        if self.keeper.is_none() {
            return;
        }
        // Take the reusable serialization buffer first so `self` can be borrowed immutably for zero-copy views.
        let mut buffer = std::mem::take(&mut self.keeper.as_mut().unwrap().save_buffer);
        buffer.clear();
        buffer.extend_from_slice(&[0u8; 8]);
        // Update bar verification before immutable borrows.
        if verify_bars {
            let _ = self.bars_to_save(true);
        }
        {
            let keeper = self.keeper.as_ref().unwrap();
            // Windows that are still on their way keep their places.
            let mut windows: Vec<SavedWindowRef<'_>> =
                Vec::with_capacity(keeper.expected.len() + self.windows.all().size_hint().0);
            for w in &keeper.expected {
                windows.push(SavedWindowRef {
                    id: w.id,
                    place: w.place.clone(),
                    app_id: w.app_id.as_deref(),
                    shortcuts: w.shortcuts,
                });
            }
            // Compute Wayland window places in a single O(N) pass over `toplevel_surfaces` grouped by client,
            // instead of scanning all toplevels per window.
            let mut by_client: HashMap<u64, Vec<(WindowId, Option<u64>)>, FastHash> = HashMap::default();
            for toplevel in self.xdg_shell_state.toplevel_surfaces() {
                let surface = toplevel.wl_surface();
                let Some(id) = self.windows.id_by_surface(surface) else { continue };
                let Some(client) = surface.client() else { continue };
                let Some(keeper_id) = client.get_data::<ClientState>().and_then(|c| c.keeper_id) else { continue };
                by_client.entry(keeper_id).or_default().push((id, self.windows.announced(toplevel)));
            }
            let mut announced_scratch: Vec<u64> = Vec::new();
            for (client, entries) in by_client {
                for (id, place) in wayland_places_for_client(client, &entries, &mut announced_scratch) {
                    let Some(con) = self.tree.find_window(id) else { continue };
                    let app_id = self.tree.get(con).window.as_ref().and_then(|w| w.class.as_deref());
                    windows.push(SavedWindowRef { id: id.0, place, app_id, shortcuts: self.shortcuts.decision(id) });
                }
            }
            for window in self.windows.all() {
                let Some(x11) = window.x11_surface() else { continue };
                let Some(id) = Windows::id_of(window) else { continue };
                let Some(con) = self.tree.find_window(id) else { continue };
                let app_id = self.tree.get(con).window.as_ref().and_then(|w| w.class.as_deref());
                windows.push(SavedWindowRef {
                    id: id.0,
                    place: Place::X11(x11.window_id()),
                    app_id,
                    shortcuts: self.shortcuts.decision(id),
                });
            }
            let bars = self.bars.saved_refs();
            let saved = SavedRef {
                tree: self.tree.saved(),
                windows: &windows,
                next_window: self.windows.last_id(),
                serial: SERIAL_COUNTER.next_serial().into(),
                binding_mode: &self.binding_mode,
                locked: self.lock.locked,
                sessions: self.sessions.save(),
                env_before: &self.env_before,
                lost_output: keeper.lost_output,
                areas: self.areas_to_save(),
                pointer: self.seat.get_pointer().map(|p| p.current_location().into()),
                bars: &bars,
                keep_picture: self.lock.allows_picture(),
                off: self.output_power.names_off(),
                key_locks: self.seat.get_keyboard().map(|k| k.modifier_state()).map(|m| (m.num_lock, m.caps_lock)),
                app_shortcuts: self.app_shortcuts.save(),
                output_changes: self.output_management.changes.iter().map(|c| c.to_line()).collect(),
                desktop: &self.desktop,
            };
            serde_json::to_writer(&mut buffer, &saved).expect("plain data");
        }
        let len = (buffer.len() - 8) as u64;
        buffer[..8].copy_from_slice(&len.to_ne_bytes());
        let keeper = self.keeper.as_mut().unwrap();
        keeper.save_pending = false;
        keeper.save_at_once = false;
        keeper.last_save = Some(Instant::now());
        for alarm in [&keeper.save_alarm, &keeper.focus_save_alarm].into_iter().flatten() {
            alarm.cancel(&self.loop_handle);
        }
        if let Err(err) = state::write_framed(&keeper.state, &buffer) {
            tracing::warn!(%err, "cannot save the layout");
        }
        keeper.save_buffer = buffer;
    }

    /// The `restart` command. Without a keeper the apps would end with ri3, so then it only reloads, like sway.
    pub fn restart(&mut self) {
        let Some(keeper) = &mut self.keeper else {
            tracing::info!("not started by ri3-session: restart only reloads the config");
            return self.reload_config();
        };
        if keeper.lost_output && !keeper.forgets_outputs {
            tracing::error!("not restarting: this ri3-session is too old to do that after a monitor was disconnected");
            self.show_message("ri3 did not restart: after a monitor was disconnected that would close your apps. \
                               Log out and in once, then it works again.");
            return self.reload_config();
        }
        if !self.backend.is_active() {
            // The next ri3 could not do anything before the user is back, and nobody sees a difference until then.
            tracing::info!("restarting once this virtual terminal is active again");
            keeper.when_back = true;
        } else if !keeper.replaces {
            keeper.tell(ToKeeper::Restart);
            self.leave();
        } else if !std::mem::replace(&mut keeper.replacing, true) {
            keeper.tell(ToKeeper::Replace);
        }
    }

    /// The user is back from another virtual terminal.
    pub fn restart_if_due(&mut self) {
        if self.keeper.as_mut().is_some_and(|k| std::mem::take(&mut k.when_back)) {
            self.restart();
        }
    }

    /// The next ri3 is ready. Keys that are down now would be lost on the way, so if there are any, this waits for a
    /// moment without one.
    fn leave_soon(&mut self) {
        if !self.is_key_down() {
            return self.leave();
        }
        let started = Instant::now();
        let check = self.loop_handle.insert_source(Timer::from_duration(KEY_CHECK), move |_, _, state| {
            if state.is_key_down() && started.elapsed() < KEYS_UP {
                return TimeoutAction::ToDuration(KEY_CHECK);
            }
            state.leave();
            TimeoutAction::Drop
        });
        if check.is_err() {
            self.leave();
        }
    }

    fn is_key_down(&self) -> bool {
        self.seat.get_keyboard().is_some_and(|k| !k.pressed_keys().is_empty())
            || self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
            || self.mouse_dragging()
            || self.app_shortcuts.is_held()
    }

    /// Saves everything and ends.
    fn leave(&mut self) {
        tracing::info!("making room for the next ri3");
        self.release_shortcuts();
        self.cancel_active_toplevel_drag_for_restart();
        self.sync_xdg_sessions();
        self.session_management.save_if_dirty();
        self.save();
        self.broadcast_json(ri3_ipc::EventType::Shutdown, br#"{"change":"restart"}"#);
        self.end_casts("ri3 restarts");
        self.restarting = true;
        self.loop_signal.stop();
    }
}

/// Computes `(WindowId, Place::Wayland)` for all managed toplevels of one client (`entries` in
/// `toplevel_surfaces()` order, each with its `announced` sequence number if known).
fn wayland_places_for_client<'a>(
    client: u64,
    entries: &'a [(WindowId, Option<u64>)],
    announced_scratch: &'a mut Vec<u64>,
) -> impl Iterator<Item = (WindowId, Place)> + 'a {
    announced_scratch.clear();
    let mut strictly_sorted = true;
    let mut prev: Option<u64> = None;
    for &(_, ann) in entries {
        if let Some(a) = ann {
            if prev.is_some_and(|p| a <= p) {
                strictly_sorted = false;
            }
            prev = Some(a);
            announced_scratch.push(a);
        } else {
            strictly_sorted = false;
        }
    }
    if !strictly_sorted {
        announced_scratch.sort_unstable();
    }
    entries.iter().enumerate().map(move |(index, &(id, ann))| {
        let order = if strictly_sorted {
            Some(index)
        } else {
            ann.map(|mine| announced_scratch.partition_point(|&other| other < mine))
        };
        (id, Place::Wayland { client, index, order })
    })
}

/// Remaining time before the next routine save may run, or `None` when it may save immediately.
fn save_cooldown(last_save: Option<Instant>, now: Instant) -> Option<Duration> {
    let elapsed = now.saturating_duration_since(last_save?);
    SAVE_INTERVAL.checked_sub(elapsed).filter(|wait| !wait.is_zero())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_places_match_announcement_order_fast_and_unsorted() {
        let mut scratch = Vec::new();
        // Fast path: strictly increasing announcements.
        let sorted = [(WindowId(1), Some(10)), (WindowId(2), Some(20)), (WindowId(3), Some(30))];
        let places: Vec<_> = wayland_places_for_client(7, &sorted, &mut scratch).collect();
        assert_eq!(places.len(), 3);
        for (i, (id, place)) in places.iter().enumerate() {
            assert_eq!(*id, WindowId(i as u64 + 1));
            assert!(matches!(place, Place::Wayland { client: 7, index, order } if *index == i && *order == Some(i)));
        }

        // Unsorted + missing announcement (fallback path): order counts strictly smaller announcements.
        let unsorted = [
            (WindowId(1), Some(30)),
            (WindowId(2), None),
            (WindowId(3), Some(10)),
            (WindowId(4), Some(20)),
        ];
        let places: Vec<_> = wayland_places_for_client(9, &unsorted, &mut scratch).collect();
        let expected = [(0, Some(2)), (1, None), (2, Some(0)), (3, Some(1))];
        for ((_, place), (exp_idx, exp_ord)) in places.iter().zip(expected) {
            assert!(
                matches!(place, Place::Wayland { client: 9, index, order } if *index == exp_idx && *order == exp_ord),
                "got {place:?}, expected ({exp_idx}, {exp_ord:?})"
            );
        }
    }

    #[test]
    fn save_cooldown_allows_isolated_changes_immediately_and_throttles_bursts() {
        let t0 = Instant::now();
        assert_eq!(save_cooldown(None, t0), None);
        assert_eq!(save_cooldown(Some(t0), t0), Some(SAVE_INTERVAL));
        assert_eq!(save_cooldown(Some(t0), t0 + Duration::from_millis(30)), Some(SAVE_INTERVAL - Duration::from_millis(30)));
        assert_eq!(save_cooldown(Some(t0), t0 + SAVE_INTERVAL), None);
        assert_eq!(save_cooldown(Some(t0), t0 + SAVE_INTERVAL + Duration::from_millis(5)), None);
    }

    #[test]
    fn burst_saves_first_and_last_state_via_alarm() {
        struct State {
            value: u32,
            saved: Vec<u32>,
            pending: bool,
            last_save: Option<Instant>,
            alarm: Alarm,
            handle: smithay::reexports::calloop::LoopHandle<'static, State>,
        }
        impl State {
            fn save_now(&mut self) {
                self.pending = false;
                self.last_save = Some(Instant::now());
                self.alarm.cancel(&self.handle);
                self.saved.push(self.value);
            }
            fn flush(&mut self) {
                if !self.pending {
                    return;
                }
                let now = Instant::now();
                if let Some(wait) = save_cooldown(self.last_save, now) {
                    self.alarm.set_earlier(&self.handle, now + wait);
                    return;
                }
                self.save_now();
            }
        }

        let mut event_loop: smithay::reexports::calloop::EventLoop<'static, State> =
            smithay::reexports::calloop::EventLoop::try_new().unwrap();
        let handle = event_loop.handle();
        let alarm = Alarm::new(&handle, |s: &mut State| {
            if s.pending {
                s.save_now();
            }
        })
        .unwrap();
        let mut state = State { value: 0, saved: Vec::new(), pending: false, last_save: None, alarm, handle };

        // Simulate a burst of 100 rapid updates: only the first saves immediately.
        for i in 1..=100 {
            state.value = i;
            state.pending = true;
            state.flush();
        }
        assert_eq!(state.saved, vec![1]);
        assert!(state.pending);
        assert!(state.alarm.is_armed());

        // Once SAVE_INTERVAL passes, the alarm saves the final state (100).
        let start = Instant::now();
        while state.saved.len() < 2 && start.elapsed() < Duration::from_millis(400) {
            event_loop.dispatch(Duration::from_millis(50), &mut state).unwrap();
        }
        assert_eq!(state.saved, vec![1, 100]);
        assert!(!state.pending);
    }
}
