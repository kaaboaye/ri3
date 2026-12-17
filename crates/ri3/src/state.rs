//! The compositor state shared by all handlers.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::backend::renderer::element::RenderElementStates;
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::desktop::{PopupManager, Space, Window, WindowSurfaceType, layer_map_for_output};
use smithay::output::Output;
use smithay::input::{Seat, SeatState};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction};
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Display, DisplayHandle, Resource};
use smithay::utils::{Clock, Logical, Monotonic, Point};
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::dmabuf::DmabufState;
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::socket::ListeningSocketSource;
use smithay::wayland::viewporter::ViewporterState;

use ri3_tree::{Owner, Rect, Settings, Tree};

use crate::backend::Backend;
use crate::config::LoadedConfig;
use crate::ipc::IpcClients;
use crate::render::{Colors, Decorations, Scene};
use crate::text::Text;
use crate::windows::Windows;
use crate::{BackendKind, Options};

/// Shortest time between two frames of the headless and nested backends (60 Hz).
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
/// How often hidden windows get frame callbacks.
pub const HIDDEN_FRAME_INTERVAL: Duration = Duration::from_secs(1);

pub struct Ri3 {
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Ri3>,
    pub loop_signal: LoopSignal,
    /// Name of our Wayland socket, given to clients as `WAYLAND_DISPLAY`.
    pub socket_name: OsString,
    /// Path of the i3 IPC socket, given to clients as `I3SOCK`.
    pub ipc_socket: PathBuf,
    /// The directory with `i3-msg`, `i3-nagbar` and so on that comes first in the `PATH` of what ri3 starts.
    pub stand_ins: Option<PathBuf>,

    pub space: Space<Window>,
    pub popups: PopupManager,
    /// The open menu that holds the keyboard and the pointer.
    pub popup_grab: crate::popups::OpenMenu,
    pub backend: Backend,
    pub tree: Tree,
    pub windows: Windows,
    pub decorations: Decorations,
    pub colors: Colors,
    pub text: Text,
    pub icons: crate::icons::Icons,
    /// The layout on screen, and the one waiting for its windows.
    pub layouts: crate::layout::Layouts,
    /// `ri3-session`, if it started this ri3: apps survive a restart then.
    pub keeper: Option<crate::restart::Keeper>,
    /// What the user's services had in their environment before ri3, to put it back at the end.
    pub env_before: SharedEnv,
    /// This ri3 ends to make room for the next one.
    pub restarting: bool,
    /// Commits waiting for a GPU to finish drawing.
    pub fences: crate::fences::Fences,
    /// What closed windows showed last, while the layout on screen still has them.
    pub closing: crate::closing::ClosingWindows,
    /// Something changed since the last frame.
    pub needs_redraw: bool,
    /// Rectangles drawn above everything (drop target and resize indicators while dragging), absolute logical.
    pub overlays: Vec<(Rect, [f32; 4])>,
    /// Headless/nested: a render is scheduled on the frame timer.
    render_scheduled: bool,
    last_render: Instant,
    /// The 1 Hz timer that sends frame callbacks to hidden windows is running.
    hidden_frames_armed: bool,

    pub config: LoadedConfig,
    /// The `-c` path, kept for `reload`.
    pub config_path_override: Option<PathBuf>,
    /// The active binding mode.
    pub binding_mode: String,
    pub ipc_clients: IpcClients,
    /// Set when this ri3 is an agent session.
    pub agent_name: Option<String>,
    /// In an agent session: the user is in it (its window has the user's keyboard focus), so agent input
    /// is refused.
    pub user_in_control: bool,
    /// Agent sessions started from this (the user's) ri3.
    pub sessions: crate::agent::Sessions,
    /// Bar processes started for the config's `bar {}` blocks.
    pub bars: crate::bars::Bars,
    /// Messages about errors on the screen.
    pub nagbars: crate::nagbar::Nagbars,
    /// Screen casts, the share picker and the portal backend.
    pub screencast: crate::screencast::ScreenCast,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    #[allow(dead_code, reason = "owns the protocol global")]
    pub xdg_decoration_state: XdgDecorationState,
    pub layer_shell: crate::layer_shell::LayerShell,
    pub shm_state: ShmState,
    #[allow(dead_code, reason = "owns the protocol global")]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Ri3>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub seat: Seat<Ri3>,
    pub xwayland: crate::xwayland::XwaylandState,
    /// linux-dmabuf; the backend creates the global when its renderer can import dmabufs.
    pub dmabuf_state: DmabufState,
    #[allow(dead_code, reason = "owns the protocol global")]
    pub viewporter_state: ViewporterState,
    #[allow(dead_code, reason = "owns the protocol global")]
    pub fractional_scale_state: FractionalScaleManagerState,
    pub output_management: crate::output_management::OutputManagementState,
    /// Session lock, idle notification and idle inhibition.
    pub lock: crate::lock::Lock,
    /// Data control, activation, pointer constraints and other small protocols.
    pub protocols: crate::protocols::Protocols,
    /// The window list for launchers and taskbars.
    pub foreign_toplevels: crate::foreign_toplevel::ForeignToplevels,
    /// Screen capture for clients (grim, wf-recorder).
    pub screencopy: crate::screencopy::Screencopy,
    /// Monitors turned off by `wlr-output-power-management` (DPMS).
    pub output_power: crate::output_power::OutputPower,
    /// Keyboard layouts and device settings from the config's `input` lines.
    pub input: crate::input_config::InputState,
    /// Mouse bindings, drags and focus-follows-mouse.
    pub mouse: crate::mouse::Mouse,
}

/// The time in frame callbacks: the system's monotonic clock, like in other compositors, so it also goes on over
/// a restart.
pub fn frame_time() -> Duration {
    Clock::<Monotonic>::new().now().into()
}

impl Ri3 {
    pub fn new(
        event_loop: &mut EventLoop<'static, Ri3>,
        display: Display<Ri3>,
        options: &Options,
    ) -> Result<Ri3, Box<dyn std::error::Error>> {
        let dh = display.handle();
        let loop_handle = event_loop.handle();

        let compositor_state = CompositorState::new::<Ri3>(&dh);
        let xdg_shell_state = XdgShellState::new::<Ri3>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Ri3>(&dh);
        let layer_shell = crate::layer_shell::LayerShell::new(&dh);
        let shm_state = ShmState::new::<Ri3>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Ri3>(&dh);
        let data_device_state = DataDeviceState::new::<Ri3>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Ri3>(&dh);
        let xwayland = crate::xwayland::XwaylandState::new(&dh);
        let mut dmabuf_state = DmabufState::new();
        let viewporter_state = ViewporterState::new::<Ri3>(&dh);
        let fractional_scale_state = FractionalScaleManagerState::new::<Ri3>(&dh);
        let output_management = crate::output_management::OutputManagementState::new(&dh);
        let lock = crate::lock::Lock::new(&dh, loop_handle.clone());
        let protocols = crate::protocols::Protocols::new(&dh, &primary_selection_state);
        let foreign_toplevels = crate::foreign_toplevel::ForeignToplevels::new(&dh);
        let screencopy = crate::screencopy::Screencopy::new(&dh);
        let output_power = crate::output_power::OutputPower::new(&dh);
        if options.agent.is_none() {
            crate::virtual_keyboard::create_global(&dh);
        }
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        seat.add_keyboard(Default::default(), 600, 25)?;
        seat.add_pointer();

        let keeper = crate::restart::Keeper::from_environment();
        if keeper.is_some() {
            crate::crash::end_quickly();
        }
        let socket_name = Self::listen_wayland(display, &loop_handle, keeper.as_ref())?;
        // The keeper's process id stays, so scripts find the next ri3 at the same place.
        let process = if keeper.is_some() { std::os::unix::process::parent_id() } else { std::process::id() };
        let ipc_socket = crate::ipc::listen(&loop_handle, options.ipc_socket.as_deref(), process)?;
        let stand_ins = crate::stand_ins::install(&socket_name);

        let mut space = Space::default();
        let backend = match options.backend {
            BackendKind::Headless | BackendKind::HeadlessGpu => Backend::Headless(crate::backend::headless::Headless::new(
                &dh,
                &mut space,
                &options.headless_outputs,
                options.backend == BackendKind::HeadlessGpu,
            )?),
            BackendKind::Winit => {
                Backend::Winit(Box::new(crate::backend::winit::init(&dh, &loop_handle, &mut space, &mut dmabuf_state)?))
            }
            BackendKind::Udev => Backend::Udev(Box::new(crate::backend::udev::Udev::new(&dh, &loop_handle)?)),
            BackendKind::Nested => {
                let title = match &options.agent {
                    Some(name) => format!("ri3 agent: {name}"),
                    None => "ri3".to_string(),
                };
                Backend::Nested(Box::new(crate::backend::nested::Nested::new(&dh, &loop_handle, &mut space, &title)?))
            }
        };


        let text = Text::default();
        let config = match (&options.agent, &options.config) {
            (Some(_), None) => crate::config::load_agent(),
            _ => crate::config::load(options.config.as_deref()),
        };
        let settings = Settings::from_config(&config.config, text.deco_height(config.config.font.as_deref()));
        let colors = crate::config::colors(&config.config);

        // The tree mirrors the backend's outputs.
        let mut tree = Tree::new(settings);
        for output in backend.outputs() {
            let Some(geo) = space.output_geometry(&output) else { continue };
            tree.add_output(&output.name(), Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h), Owner::User);
        }

        tracing::info!(
            wayland = ?socket_name,
            ipc = %ipc_socket.display(),
            backend = ?options.backend,
            "ri3 is running"
        );

        Ok(Ri3 {
            display_handle: dh,
            loop_handle,
            loop_signal: event_loop.get_signal(),
            socket_name,
            ipc_socket,
            stand_ins,
            space,
            popups: PopupManager::default(),
            popup_grab: Default::default(),
            backend,
            tree,
            windows: Windows::default(),
            decorations: Decorations::default(),
            colors,
            text,
            icons: Default::default(),
            layouts: Default::default(),
            keeper,
            env_before: Vec::new(),
            restarting: false,
            fences: Default::default(),
            closing: Default::default(),
            needs_redraw: true,
            overlays: Vec::new(),
            render_scheduled: false,
            last_render: Instant::now(),
            hidden_frames_armed: false,
            config,
            config_path_override: options.config.clone(),
            binding_mode: "default".into(),
            ipc_clients: IpcClients::default(),
            agent_name: options.agent.clone(),
            user_in_control: false,
            sessions: Default::default(),
            bars: Default::default(),
            nagbars: Default::default(),
            screencast: Default::default(),
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            seat,
            xwayland,
            dmabuf_state,
            viewporter_state,
            fractional_scale_state,
            output_management,
            lock,
            protocols,
            foreign_toplevels,
            screencopy,
            output_power,
            input: Default::default(),
            mouse: Default::default(),
        })
    }

    fn listen_wayland(
        display: Display<Ri3>,
        loop_handle: &LoopHandle<'static, Ri3>,
        keeper: Option<&crate::restart::Keeper>,
    ) -> Result<OsString, Box<dyn std::error::Error>> {
        let name = match keeper {
            // It brings the clients, see `Ri3::listen_to_keeper`.
            Some(keeper) => OsString::from(&keeper.display),
            None => {
                let socket = ListeningSocketSource::new_auto()?;
                let name = socket.socket_name().to_os_string();
                loop_handle.insert_source(socket, |stream, _, state| {
                    if let Err(err) = state.display_handle.insert_client(stream, Arc::new(ClientState::default())) {
                        tracing::warn!(?err, "failed to add Wayland client");
                    }
                })?;
                name
            }
        };
        loop_handle.insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, state| {
            // Safety: the display is never dropped while the loop runs.
            unsafe { display.get_mut().dispatch_clients(state)? };
            Ok(PostAction::Continue)
        })?;
        Ok(name)
    }

    /// Runs after every event loop iteration.
    pub fn after_dispatch(&mut self) {
        self.manage_new_toplevels();
        let effects = self.tree.take_effects();
        if !effects.is_empty() {
            self.apply_effects(effects);
            self.apply_layout();
        }
        for event in self.tree.take_events() {
            self.broadcast(event.event_type, &event.payload);
        }
        if let Backend::Nested(nested) = &self.backend {
            nested.flush();
        }
        self.lock_sync_outputs();
        self.update_idle_inhibit();
        self.space.refresh();
        self.popups.cleanup();
        self.finish_popup_grab();
        if self.needs_redraw {
            self.damage_casts();
            match &mut self.backend {
                Backend::Udev(_) => {}
                Backend::Winit(b) => b.request_redraw(),
                Backend::Headless(_) | Backend::Nested(_) => self.schedule_render(),
            }
        }
        self.udev_render_pending();
        if let Err(err) = self.display_handle.flush_clients() {
            tracing::warn!(?err, "failed to flush clients");
        }
    }

    pub fn scene(&mut self) -> (Scene<'_>, &mut Backend) {
        (
            Scene {
                layout: self.layouts.current(),
                windows: &self.windows,
                closing: &self.closing,
                decorations: &mut self.decorations,
                colors: &self.colors,
                text: &mut self.text,
                icons: &mut self.icons,
                config: &self.config.config,
                lock: &self.lock,
                overlays: &self.overlays,
                picker: self.screencast.picker.as_mut(),
            },
            &mut self.backend,
        )
    }

    /// Headless and nested outputs have no vblank: render once something changed, at most once per frame
    /// interval. Nothing changes → no wakeups.
    fn schedule_render(&mut self) {
        if self.render_scheduled {
            return;
        }
        self.render_scheduled = true;
        let delay = (self.last_render + FRAME_INTERVAL).saturating_duration_since(Instant::now());
        let scheduled = self.loop_handle.insert_source(Timer::from_duration(delay), |_, _, state| {
            state.render_scheduled = false;
            state.render();
            TimeoutAction::Drop
        });
        if scheduled.is_err() {
            self.render_scheduled = false;
        }
    }

    /// Renders all outputs and sends frame callbacks.
    pub fn render(&mut self) {
        self.last_render = Instant::now();
        if tracing::enabled!(target: "ri3::frames", tracing::Level::DEBUG) {
            tracing::debug!(target: "ri3::frames", torn = self.layout_is_torn(), "frame");
        }
        let (mut scene, backend) = self.scene();
        backend.render(&mut scene);
        self.needs_redraw = false;
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            self.lock_frame_done(&output);
            let feedback = self.take_presentation_feedback(&output, &RenderElementStates::default());
            self.presented(&output, feedback, None);
            self.screencopy_frame_done(&output);
            self.send_output_frames(&output);
        }
        self.send_hidden_frames();
    }

    /// Frame callbacks after `output` drew a frame, for everything visible on it: the lock surface while locked,
    /// else its windows and layer surfaces.
    pub fn send_output_frames(&self, output: &Output) {
        let elapsed = frame_time();
        let now = Some(Duration::ZERO);
        if self.lock.locked {
            if let Some(lock) = self.lock.surface(output) {
                send_frames_surface_tree(lock.wl_surface(), output, elapsed, now, |_, _| Some(output.clone()));
            }
            return;
        }
        for window in self.space.elements() {
            if self.space.outputs_for_element(window).contains(output) {
                window.send_frame(output, elapsed, now, |_, _| Some(output.clone()));
            }
        }
        for layer in layer_map_for_output(output).layers() {
            layer.send_frame(output, elapsed, now, |_, _| Some(output.clone()));
        }
    }

    /// Whether `output` shows nothing of ri3: its monitor is off, or another VT is active.
    pub fn is_blank(&self, output: &Output) -> bool {
        self.output_power.is_off(output) || !self.backend.is_active()
    }

    /// Whether the desktop on `output` cannot be seen: the session is locked or the output blank.
    fn is_dark(&self, output: &Output) -> bool {
        self.lock.locked || self.is_blank(output)
    }

    /// Whether nobody can see `window`: another workspace, a background tab, a locked session, a dark monitor.
    fn is_hidden(&self, window: &Window) -> bool {
        self.space.outputs_for_element(window).iter().all(|o| self.is_dark(o))
    }

    /// What is not on screen gets frame callbacks at most once per [`HIDDEN_FRAME_INTERVAL`]: often enough that
    /// clients waiting for one never hang, rarely enough that hidden animations cost (almost) nothing.
    pub fn send_hidden_frames(&self) {
        let Some(output) = self.space.outputs().next() else { return };
        let elapsed = frame_time();
        let throttle = Some(HIDDEN_FRAME_INTERVAL);
        for window in self.windows.all().filter(|w| self.is_hidden(w)) {
            window.send_frame(output, elapsed, throttle, |_, _| None);
        }
        for output in self.space.outputs().filter(|o| self.is_dark(o)) {
            for layer in layer_map_for_output(output).layers() {
                layer.send_frame(output, elapsed, throttle, |_, _| None);
            }
        }
    }

    fn has_hidden_surfaces(&self) -> bool {
        self.windows.all().any(|w| self.is_hidden(w))
            || self.space.outputs().any(|o| self.is_dark(o) && layer_map_for_output(o).layers().next().is_some())
    }

    /// Keeps a 1 Hz timer for hidden surfaces' frame callbacks, only while there are any.
    pub fn arm_hidden_frames(&mut self) {
        if self.hidden_frames_armed || !self.has_hidden_surfaces() {
            return;
        }
        self.hidden_frames_armed = true;
        let armed = self.loop_handle.insert_source(Timer::from_duration(HIDDEN_FRAME_INTERVAL), |_, _, state| {
            state.send_hidden_frames();
            if state.has_hidden_surfaces() {
                TimeoutAction::ToDuration(HIDDEN_FRAME_INTERVAL)
            } else {
                state.hidden_frames_armed = false;
                TimeoutAction::Drop
            }
        });
        if armed.is_err() {
            self.hidden_frames_armed = false;
        }
    }

    /// Runs an i3 command string for the user (key bindings, `i3-msg`) and returns i3's per-command results.
    pub fn run_user_command(&mut self, input: &str) -> Vec<ri3_ipc::reply::CommandResult> {
        let outcome = self.tree.run_command_str(input, &Owner::User);
        self.apply_effects(outcome.effects);
        self.apply_layout();
        outcome.results
    }

    /// Carries out what commands asked the compositor to do.
    pub fn apply_effects(&mut self, effects: Vec<ri3_tree::Effect>) {
        use ri3_tree::Effect;
        for effect in effects {
            match effect {
                Effect::Exec { command, .. } => self.spawn(&command),
                Effect::Kill { window, mode } => self.kill_window(window, mode),
                Effect::Mode { name } => {
                    let pango = self.config.config.mode(&name).is_some_and(|m| m.pango_markup);
                    if name == "default" || self.config.config.mode(&name).is_some() {
                        self.binding_mode = name.clone();
                        self.broadcast(ri3_ipc::EventType::Mode, &serde_json::json!({ "change": name, "pango_markup": pango }));
                    } else {
                        tracing::warn!(%name, "no such binding mode");
                    }
                }
                Effect::Exit => {
                    self.broadcast(ri3_ipc::EventType::Shutdown, &serde_json::json!({ "change": "exit" }));
                    self.sessions.stop_all();
                    self.loop_signal.stop();
                }
                Effect::Reload => self.reload_config(),
                Effect::Restart => self.restart(),
                Effect::Bar { command } => self.bar_command(&command),
                Effect::WarpPointer { x, y } => self.warp_pointer(x, y),
                Effect::OutputPower { output, power } => self.output_power_command(&output, power),
            }
        }
    }

    fn kill_window(&mut self, id: ri3_tree::WindowId, mode: ri3_config::command::KillMode) {
        let Some(window) = self.windows.get(id).cloned() else { return };
        if let Some(x11) = window.x11_surface() {
            return self.kill_x11(x11, mode);
        }
        let Some(toplevel) = window.toplevel() else { return };
        match mode {
            ri3_config::command::KillMode::Window => toplevel.send_close(),
            ri3_config::command::KillMode::Client => {
                if let Ok(client) = self.display_handle.get_client(toplevel.wl_surface().id()) {
                    self.display_handle.backend_handle().kill_client(client.id(), DisconnectReason::ConnectionClosed);
                }
            }
        }
    }

    pub fn warp_pointer(&mut self, x: i32, y: i32) {
        let pointer = self.seat.get_pointer().unwrap();
        let location = Point::from((x as f64, y as f64));
        let under = self.surface_under(location);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let time = smithay::backend::input::InputTime::now();
        pointer.motion(self, under, &smithay::input::pointer::MotionEvent { location, serial, time });
        pointer.frame(self);
        self.tree.set_pointer_position(&Owner::User, x, y);
    }

    /// Starts `command` through `sh -c` in the session environment (with our Xwayland as `DISPLAY`).
    pub fn spawn(&self, command: &str) {
        match self.session_command(command).spawn() {
            // Reap it in the background so it never lingers as a zombie.
            Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
            Err(err) => tracing::warn!(%command, ?err, "failed to spawn"),
        }
    }

    /// `sh -c command` in the session environment.
    pub fn session_command(&self, command: &str) -> std::process::Command {
        let mut cmd = self.session_program(Path::new("/bin/sh"));
        cmd.arg("-c").arg(command);
        cmd
    }

    /// `program` in the session environment.
    pub fn session_program(&self, program: &Path) -> std::process::Command {
        let mut cmd = std::process::Command::new(program);
        cmd.env_remove("DISPLAY").envs(self.session_env());
        if let Some(dir) = &self.stand_ins {
            cmd.env("PATH", crate::stand_ins::search_path(dir));
        }
        cmd
    }

    /// What programs of this session need to find it: our Wayland socket, Xwayland's display, the IPC socket.
    fn session_env(&self) -> Vec<(&'static str, OsString)> {
        let mut env: Vec<(&'static str, OsString)> = vec![
            ("WAYLAND_DISPLAY", self.socket_name.clone()),
            ("XDG_SESSION_TYPE", "wayland".into()),
            ("XDG_CURRENT_DESKTOP", "ri3".into()),
            (ri3_ipc::SOCKET_ENV, self.ipc_socket.clone().into()),
            (ri3_ipc::RI3_SOCKET_ENV, self.ipc_socket.clone().into()),
        ];
        // Electron 28 to 37 only run on Wayland when told to; newer ones go by XDG_SESSION_TYPE.
        if std::env::var_os("ELECTRON_OZONE_PLATFORM_HINT").is_none() {
            env.push(("ELECTRON_OZONE_PLATFORM_HINT", "auto".into()));
        }
        if let Some(display) = self.xwayland.display {
            env.push(("DISPLAY", format!(":{display}").into()));
        }
        if let Some(name) = &self.agent_name {
            // Chromium and Chrome run once per profile: with the user's profile they would open the page in the
            // user's running browser instead of here. Kept per session name, so logins survive.
            env.push(("CHROME_CONFIG_HOME", crate::agent::session_state_dir(name).join("config").into()));
        }
        env
    }

    /// Gives the session environment to programs D-Bus starts on demand, like the portal behind Chromium's file
    /// chooser. Otherwise they open their windows wherever D-Bus itself was started, for an agent session in the
    /// user's ri3. Only for a bus that belongs to this session: an agent's private one, or the user's on real
    /// hardware (where systemd's user services get it too).
    ///
    /// Remembers what the user's services had before, for [`restore_session_env`].
    pub fn export_session_env(&mut self) {
        let systemd = matches!(self.backend, Backend::Udev(_));
        if !systemd && std::env::var_os(crate::agent::PRIVATE_BUS_ENV).is_none() {
            return;
        }
        // After a restart that is already known: the services have what the previous ri3 gave them.
        if systemd && self.env_before.is_empty() {
            self.env_before = shared_env(self.session_env().into_iter().map(|(name, _)| name));
        }
        let mut cmd = std::process::Command::new("dbus-update-activation-environment");
        cmd.args(systemd.then_some("--systemd"));
        for (name, value) in self.session_env() {
            let mut assignment = OsString::from(format!("{name}="));
            assignment.push(value);
            cmd.arg(assignment);
        }
        match cmd.status() {
            Ok(status) if status.success() => {}
            result => tracing::warn!(?result, "could not update D-Bus's environment; portals may not work"),
        }
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        if let Some(hit) = self.lock_surface_under(pos) {
            return hit;
        }
        if self.screencast.picker.is_some() {
            return None;
        }
        if let Some(hit) = self.layer_surface_under(pos, true) {
            return Some(hit);
        }
        self.space
            .element_under(pos)
            .and_then(|(window, location)| {
                window
                    .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + location).to_f64()))
            })
            .or_else(|| self.layer_surface_under(pos, false))
    }
}

/// Variables with the values they had, if any.
pub type SharedEnv = Vec<(String, Option<String>)>;

/// What the user's systemd has for `names`. Another session of the same user, like i3 on the next VT, put it there
/// and shares it with ri3.
fn shared_env(names: impl Iterator<Item = &'static str>) -> SharedEnv {
    let output = std::process::Command::new("systemctl").args(["--user", "show-environment"]).output();
    let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let value = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=')).map(str::to_string);
    names.map(|name| (name.to_string(), value(name))).collect()
}

/// Puts back what [`Ri3::export_session_env`] replaced, so services started after ri3 is gone find the session that
/// is still there.
pub fn restore_session_env(before: SharedEnv) {
    let run = |program: &str, args: &[&str], values: Vec<String>| {
        if !values.is_empty() {
            let result = std::process::Command::new(program).args(args).args(values).status();
            if !result.as_ref().is_ok_and(|s| s.success()) {
                tracing::warn!(?result, "could not restore the environment of the user's services");
            }
        }
    };
    let (set, unset): (SharedEnv, SharedEnv) = before.into_iter().partition(|(_, value)| value.is_some());
    let assignments = set.into_iter().map(|(name, value)| format!("{name}={}", value.unwrap_or_default())).collect();
    run("dbus-update-activation-environment", &["--systemd"], assignments);
    run("systemctl", &["--user", "unset-environment"], unset.into_iter().map(|(name, _)| name).collect());
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// The connection's number at `ri3-session`, which outlives this ri3.
    pub keeper_id: Option<u64>,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
