//! The compositor state shared by all handlers.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use smithay::desktop::{PopupManager, Space, Window, WindowSurfaceType};
use smithay::input::{Seat, SeatState};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction};
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Display, DisplayHandle, Resource};
use smithay::utils::{Logical, Point};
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
use crate::render::{Colors, Decorations, Scene, is_cut_off};
use crate::text::Text;
use crate::windows::Windows;
use crate::environment::SharedEnv;
use crate::frames::FrameClock;
use crate::{BackendKind, Options};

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
    /// `PATH` with [`Self::stand_ins`] prepended, built once at startup.
    pub stand_ins_path: Option<OsString>,
    /// The guide for AI agents.
    pub guide: Option<PathBuf>,

    pub space: Space<Window>,
    pub popups: PopupManager,
    /// Live popup surfaces tracked by `popups`, so hit-testing skips `PopupManager::popups_for_surface` when empty.
    pub active_popups: Vec<WlSurface>,
    /// A surface may not know its output's scale yet: a new surface, subsurface, popup, window or layer surface, or the
    /// outputs changed. [`Ri3::update_surface_scales`] then tells all of them; otherwise only windows whose output has
    /// another scale or transform than they were told, and those that have not drawn yet.
    pub scales_dirty: bool,
    /// The scale (in 120ths) and transform of the only output, once every window was told it and has drawn: with
    /// `scales_dirty` unset, [`Ri3::update_surface_scales`] has nothing to tell.
    pub last_single_output_scale: Option<(u32, smithay::utils::Transform)>,
    /// Whether `space.refresh()` and `popups.cleanup()` should run in `after_dispatch`: after a commit that may change
    /// where a surface is (not the next picture of a window of the same size), a surface or menu that ended, an IPC
    /// request, and with every new layout or picture (`layout_changed`, `needs_redraw`). Not for pointer motion, a vblank
    /// or a client's request that changes nothing until it commits (mpv asks for its next frame callback as soon as it
    /// has the last one: a turn of its own each frame).
    pub needs_refresh: bool,
    /// Counts what may change the surface under a point other than a new layout on screen: a commit, a surface or
    /// subsurface made or destroyed, a layer surface or X11 menu that comes, goes or moves, a window taken off the
    /// screen, other outputs. The surface under the pointer is remembered while it stays the same (see
    /// [`crate::pointer_focus::UnderPointer`]).
    pub surface_gen: u64,
    /// Counts changes of the outputs (which there are, where and how large): the pointer's output is remembered while
    /// it stays the same.
    pub output_gen: u64,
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
    /// How long the last changes took to get there.
    pub timings: crate::timings::Timings,
    /// `ri3-session`, if it started this ri3: apps survive a restart then.
    pub keeper: Option<crate::restart::Keeper>,
    /// Ends an Xwayland that stopped answering, see [`crate::watchdog`].
    pub watchdog: Option<std::sync::Arc<crate::watchdog::Watchdog>>,
    /// What the user's services had in their environment before ri3, to put it back at the end.
    pub env_before: SharedEnv,
    /// After a restart, until the desktop is complete again.
    pub handover: Option<crate::handover::Handover>,
    /// This ri3 ends to make room for the next one.
    pub restarting: bool,
    /// Commits waiting for a GPU to finish drawing.
    pub fences: crate::fences::Fences,
    /// What closed windows showed last, while the layout on screen still has them.
    pub closing: crate::closing::ClosingWindows,
    /// Something changed since the last frame on every output.
    pub needs_redraw: bool,
    /// Outputs that specifically changed since the last frame (avoids waking unrelated monitors).
    pub damaged_outputs: Vec<smithay::output::Output>,
    /// Outputs where only the pointer moved since the last frame (eligible for hardware cursor fast path).
    pub cursor_damaged_outputs: Vec<smithay::output::Output>,
    /// The cursor image changed (client `set_cursor`, drag icon, or cursor surface commit).
    pub cursor_image_dirty: bool,
    /// A new layout is to be drawn: this does not wait for the pace of clients that draw nothing new.
    pub layout_changed: bool,
    /// A layout shown moved, showed or hid windows: which windows nobody sees is looked at again once `space.refresh()`
    /// knows where they are ([`Ri3::arm_hidden_frames`]). Not after a layout that only changed the focus, which with 45
    /// windows elsewhere cost a change of focus 3 % of its work.
    pub hidden_frames_dirty: bool,
    /// Rectangles drawn above everything (drop target and resize indicators while dragging), absolute logical.
    pub overlays: Vec<(Rect, [f32; 4])>,
    pub frame_clock: FrameClock,
    /// Turns of the event loop since ri3 started, for `ri3-msg -t frames`: what waits on time alone should cost few.
    pub loop_turns: u64,

    pub config: LoadedConfig,
    /// The `-c` path, kept for `reload`.
    pub config_path_override: Option<PathBuf>,
    /// The active binding mode.
    pub binding_mode: String,
    pub ipc_clients: IpcClients,
    /// Set when this ri3 is an agent session.
    pub agent_name: Option<String>,
    /// What it knows about that.
    pub agent: crate::agent::AgentState,
    /// Agent sessions started from this (the user's) ri3.
    pub sessions: crate::agent::sessions::Sessions,
    /// Bar processes started for the config's `bar {}` blocks.
    pub bars: crate::bars::Bars,
    /// Messages about errors on the screen.
    pub nagbars: crate::nagbar::Nagbars,
    /// The portals ri3 offers to apps on the session bus.
    pub portal: Option<crate::portal::Portal>,
    /// HMAC-signed persistent portal grants (RemoteDesktop and InputCapture).
    pub portal_grants: crate::portal_grants::PortalGrants,
    pub screencast: crate::screencast::ScreenCast,
    pub screenshots: crate::screenshot::Screenshots,
    /// Shortcuts of apps that work everywhere.
    pub app_shortcuts: crate::app_shortcuts::AppShortcuts,
    /// Emulated Input Server (EIS / libei) connections for RemoteDesktop and InputCapture.
    pub eis: crate::eis::EisServer,
    /// RemoteDesktop portal sessions.
    pub remote_desktop: crate::remote_desktop::RemoteDesktop,
    /// InputCapture portal sessions.
    pub input_capture: crate::input_capture::InputCapture,
    /// Questions on the screen.
    pub prompts: crate::prompt::Prompts,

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
    /// Whether apps get the primary selection protocol: `primary_selection` in the config.
    pub primary_selection_shown: Arc<AtomicBool>,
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
    /// When clients' next pictures may come (fifo, commit-timing).
    pub pacing: crate::pacing::Pacing,
    /// Night light: programs' gamma ramps for the monitors.
    pub gamma: crate::gamma::GammaControls,
    /// What the bar's controls switch: night light, staying awake.
    pub desktop: crate::desktop::Desktop,
    /// Workspaces for other bars and pagers.
    pub ext_workspaces: crate::ext_workspace::ExtWorkspaces,
    /// The window list for launchers and taskbars.
    pub foreign_toplevels: crate::foreign_toplevel::ForeignToplevels,
    /// Screen capture for clients (grim, wf-recorder).
    pub screencopy: crate::screencopy::Screencopy,
    /// Monitors turned off by `wlr-output-power-management` (DPMS).
    pub output_power: crate::output_power::OutputPower,
    /// Keyboard layouts and device settings from the config's `input` lines.
    pub input: crate::input_config::InputState,
    /// Modifiers physically held on local input devices (excluding RemoteDesktop portal injection).
    pub local_mods: crate::input::LocalModifiers,
    /// Mouse bindings, drags and focus-follows-mouse.
    pub mouse: crate::mouse::Mouse,
    /// Drawing tablet stylus routing, pointer emulation and tool cursor state.
    pub tablet: crate::tablet::TabletState,
    pub text_fields: crate::text_input::TextFields,
    pub input_method: crate::input_method::InputMethod,
    /// Apps that want ri3's key bindings for themselves.
    pub shortcuts: crate::shortcuts::Shortcuts,
    /// What apps drag and drop.
    pub drag: crate::drag::Drag,
    /// `xdg-toplevel-drag-v1`: windows moved along with a drag-and-drop operation.
    pub toplevel_drag: crate::toplevel_drag::ToplevelDrag,
    /// `xdg-session-management-v1`: persistent window placement per application session.
    pub session_management: crate::session_management::SessionManagement,
}

/// The Wayland globals, with the seat and its keymap, which ri3 makes before the previous ri3 is gone: compiling the
/// keymap takes milliseconds that would otherwise be part of the restart.
pub struct Globals {
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    xdg_decoration_state: XdgDecorationState,
    layer_shell: crate::layer_shell::LayerShell,
    shm_state: ShmState,
    output_manager_state: OutputManagerState,
    data_device_state: DataDeviceState,
    primary_selection_shown: Arc<AtomicBool>,
    primary_selection_state: PrimarySelectionState,
    xwayland: crate::xwayland::XwaylandState,
    dmabuf_state: DmabufState,
    viewporter_state: ViewporterState,
    fractional_scale_state: FractionalScaleManagerState,
    output_management: crate::output_management::OutputManagementState,
    lock: crate::lock::Lock,
    protocols: crate::protocols::Protocols,
    pacing: crate::pacing::Pacing,
    foreign_toplevels: crate::foreign_toplevel::ForeignToplevels,
    screencopy: crate::screencopy::Screencopy,
    output_power: crate::output_power::OutputPower,
    shortcuts: crate::shortcuts::Shortcuts,
    seat_state: SeatState<Ri3>,
    seat: Seat<Ri3>,
    input: crate::input_config::InputState,
}

impl Globals {
    pub fn new(
        display: &Display<Ri3>,
        loop_handle: &LoopHandle<'static, Ri3>,
        options: &Options,
        keeper: Option<&crate::restart::Keeper>,
        config: &ri3_config::config::Config,
    ) -> Result<Globals, Box<dyn std::error::Error>> {
        let dh = display.handle();
        let compositor_state = CompositorState::new::<Ri3>(&dh);
        let xdg_shell_state = XdgShellState::new::<Ri3>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Ri3>(&dh);
        let layer_shell = crate::layer_shell::LayerShell::new(&dh);
        let shm_state = ShmState::new::<Ri3>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Ri3>(&dh);
        let data_device_state = DataDeviceState::new::<Ri3>(&dh);
        // Like sway, `primary_selection disabled` keeps the protocol from apps that start from then on. Taking a selection
        // away after an app made it instead makes GTK 3 drop it, so text cannot even be selected to copy it.
        let primary_selection_shown = Arc::new(AtomicBool::new(config.primary_selection));
        let shown = primary_selection_shown.clone();
        let primary_selection_state =
            PrimarySelectionState::new_with_filter::<Ri3, _>(&dh, move |_| shown.load(Ordering::Relaxed));
        let xwayland = crate::xwayland::XwaylandState::new(&dh, options.xwayland);
        let dmabuf_state = DmabufState::new();
        let viewporter_state = ViewporterState::new::<Ri3>(&dh);
        let fractional_scale_state = FractionalScaleManagerState::new::<Ri3>(&dh);
        let output_management = crate::output_management::OutputManagementState::new(&dh);
        let lock = crate::lock::Lock::new(&dh, loop_handle.clone());
        let advertise_tablet = keeper.is_none_or(|k| k.tablet_farewells);
        let protocols = crate::protocols::Protocols::new(&dh, &primary_selection_state, advertise_tablet);
        let pacing = crate::pacing::Pacing::new(&dh, loop_handle);
        crate::ext_workspace::create_global(&dh);
        crate::tearing_control::create_global(&dh);
        crate::toplevel_drag::create_global(&dh);
        let foreign_toplevels = crate::foreign_toplevel::ForeignToplevels::new(&dh);
        let screencopy = crate::screencopy::Screencopy::new(&dh);
        let output_power = crate::output_power::OutputPower::new(&dh);
        let shortcuts = crate::shortcuts::Shortcuts::new(&dh);
        // In an agent session the agent types, and writes into text fields.
        if options.agent.is_none() {
            crate::session_management::create_global(&dh);
            crate::virtual_keyboard::create_global(&dh);
            crate::virtual_pointer::create_global(&dh);
            crate::gamma::create_global(&dh);
            crate::input_method::create_global(&dh);
        }
        crate::text_input::create_global(&dh);
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        // A nested ri3 types with the parent's keymap (see `crate::input_config`).
        let nested = options.backend == BackendKind::Nested;
        let input = crate::input_config::InputState::default();
        let input = match crate::input_config::seat_keyboard(config) {
            (xkb, delay, rate) if !nested => match seat.add_keyboard(xkb.xkb_config(), delay, rate) {
                Ok(_) => {
                    tracing::info!(?xkb, "keyboard layout");
                    input.with_keymap(xkb)
                }
                Err(err) => {
                    tracing::error!(?xkb, ?err, "invalid keyboard layout, keeping the previous one");
                    seat.add_keyboard(Default::default(), delay, rate)?;
                    input
                }
            },
            (_, delay, rate) => {
                seat.add_keyboard(Default::default(), delay, rate)?;
                input
            }
        };
        seat.add_pointer();
        Ok(Globals {
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell,
            shm_state,
            output_manager_state,
            data_device_state,
            primary_selection_shown,
            primary_selection_state,
            xwayland,
            dmabuf_state,
            viewporter_state,
            fractional_scale_state,
            output_management,
            lock,
            protocols,
            pacing,
            foreign_toplevels,
            screencopy,
            output_power,
            shortcuts,
            seat_state,
            seat,
            input,
        })
    }
}

impl Ri3 {
    pub fn new(
        event_loop: &mut EventLoop<'static, Ri3>,
        display: Display<Ri3>,
        globals: Globals,
        options: &Options,
        mut keeper: Option<crate::restart::Keeper>,
        prepared: crate::prepare::Prepared,
    ) -> Result<Ri3, Box<dyn std::error::Error>> {
        let dh = display.handle();
        let loop_handle = event_loop.handle();
        let Globals {
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell,
            shm_state,
            output_manager_state,
            data_device_state,
            primary_selection_shown,
            primary_selection_state,
            xwayland,
            mut dmabuf_state,
            viewporter_state,
            fractional_scale_state,
            output_management,
            lock,
            protocols,
            pacing,
            foreign_toplevels,
            screencopy,
            output_power,
            shortcuts,
            seat_state,
            seat,
            input,
        } = globals;
        // What the previous ri3 saved as it left.
        let session_store_path = if options.agent.is_some() || matches!(options.backend, BackendKind::Nested | BackendKind::Winit) {
            None
        } else {
            Some(crate::session_management::SessionStore::path())
        };
        let session_management = crate::session_management::SessionManagement::load(session_store_path);

        let display_name = options.supervisor.map(crate::agent::display_name);
        let socket_name = Self::listen_wayland(display, &loop_handle, keeper.as_ref(), display_name.as_deref())?;
        // The keeper's process id stays, so scripts find the next ri3 at the same place.
        let process = if keeper.is_some() { std::os::unix::process::parent_id() } else { std::process::id() };
        let ipc_socket = crate::ipc::listen(&loop_handle, options.ipc_socket.as_deref(), process)?;
        let stand_ins = crate::stand_ins::install(&socket_name, options.agent.is_some());
        let stand_ins_path = stand_ins.as_deref().map(crate::stand_ins::search_path);
        let guide = crate::guide::install();

        let mut space = Space::default();
        let backend = match options.backend {
            BackendKind::Headless | BackendKind::HeadlessGpu => Backend::Headless(crate::backend::headless::Headless::new(
                &dh,
                &loop_handle,
                &mut space,
                &options.headless_outputs,
                options.backend == BackendKind::HeadlessGpu,
            )?),
            BackendKind::Winit => {
                Backend::Winit(Box::new(crate::backend::winit::init(&dh, &loop_handle, &mut space, &mut dmabuf_state)?))
            }
            BackendKind::Udev => {
                let seat = keeper.as_mut().and_then(|k| k.seat.take());
                Backend::Udev(Box::new(crate::backend::udev::Udev::new(&dh, &loop_handle, seat)?))
            }
            BackendKind::Nested => {
                let title = match &options.agent {
                    Some(name) => crate::agent::window_title(name, false),
                    None => "ri3".to_string(),
                };
                Backend::Nested(Box::new(crate::backend::nested::Nested::new(&dh, &loop_handle, &mut space, &title)?))
            }
        };

        let crate::prepare::Prepared { config, text, .. } = prepared;
        let settings = Settings::from_config(&config.config, text.deco_height(config.config.font.as_deref()));
        let colors = crate::config::colors(&config.config);

        // The tree mirrors the backend's outputs.
        let mut tree = Tree::new(settings);
        tree.set_event_mask(0);
        let outputs: Vec<(String, Rect)> = backend
            .outputs()
            .into_iter()
            .filter_map(|output| {
                let geo = space.output_geometry(&output)?;
                Some((output.name(), Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h)))
            })
            .collect();
        tree.set_outputs(&outputs, &Owner::User);
        if let Some(pos) = seat.get_pointer().map(|p| p.current_location()) {
            tree.set_pointer_position(&Owner::User, pos.x.round() as i32, pos.y.round() as i32);
        }

        tracing::info!(
            wayland = ?socket_name,
            ipc = %ipc_socket.display(),
            backend = ?options.backend,
            "ri3 is running"
        );

        let layouts = crate::layout::Layouts::new(&loop_handle);
        let frame_clock = FrameClock::new(&loop_handle);
        if let Some(keeper) = &mut keeper {
            keeper.init_timers(&loop_handle);
        }

        Ok(Ri3 {
            display_handle: dh,
            loop_handle,
            loop_signal: event_loop.get_signal(),
            socket_name,
            ipc_socket,
            stand_ins,
            stand_ins_path,
            guide,
            space,
            popups: PopupManager::default(),
            active_popups: Vec::new(),
            scales_dirty: true,
            last_single_output_scale: None,
            needs_refresh: true,
            surface_gen: 0,
            output_gen: 0,
            popup_grab: Default::default(),
            backend,
            tree,
            windows: Windows::default(),
            decorations: Decorations::default(),
            colors,
            text,
            icons: Default::default(),
            layouts,
            timings: Default::default(),
            keeper,
            watchdog: None,
            env_before: Vec::new(),
            handover: None,
            restarting: false,
            fences: Default::default(),
            closing: Default::default(),
            needs_redraw: true,
            damaged_outputs: Vec::new(),
            cursor_damaged_outputs: Vec::new(),
            cursor_image_dirty: false,
            layout_changed: false,
            hidden_frames_dirty: true,
            overlays: Vec::new(),
            frame_clock,
            loop_turns: 0,
            config,
            config_path_override: options.config.clone(),
            binding_mode: "default".into(),
            ipc_clients: IpcClients::default(),
            agent_name: options.agent.clone(),
            agent: crate::agent::AgentState::new(options.supervisor),
            sessions: Default::default(),
            bars: Default::default(),
            nagbars: Default::default(),
            portal: None,
            portal_grants: Default::default(),
            screencast: Default::default(),
            screenshots: Default::default(),
            app_shortcuts: Default::default(),
            eis: Default::default(),
            remote_desktop: Default::default(),
            input_capture: Default::default(),
            prompts: Default::default(),
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            primary_selection_shown,
            seat,
            xwayland,
            dmabuf_state,
            viewporter_state,
            fractional_scale_state,
            output_management,
            lock,
            protocols,
            pacing,
            gamma: Default::default(),
            desktop: Default::default(),
            ext_workspaces: Default::default(),
            foreign_toplevels,
            screencopy,
            output_power,
            input,
            local_mods: Default::default(),
            mouse: Default::default(),
            tablet: Default::default(),
            shortcuts,
            text_fields: Default::default(),
            input_method: Default::default(),
            drag: Default::default(),
            toplevel_drag: Default::default(),
            session_management,
        })
    }

    fn listen_wayland(
        display: Display<Ri3>,
        loop_handle: &LoopHandle<'static, Ri3>,
        keeper: Option<&crate::restart::Keeper>,
        name: Option<&str>,
    ) -> Result<OsString, Box<dyn std::error::Error>> {
        let name = match keeper {
            // It brings the clients, see `Ri3::listen_to_keeper`.
            Some(keeper) => OsString::from(&keeper.display),
            None => {
                let socket = name.map_or_else(ListeningSocketSource::new_auto, ListeningSocketSource::with_name)?;
                let name = socket.socket_name().to_os_string();
                loop_handle.insert_source(socket, |stream, _, state| {
                    let pid = crate::security::peer_pid(&stream);
                    let origin = crate::security::origin_of(pid, &state.sessions.pids());
                    let data = Arc::new(ClientState { origin, ..ClientState::default() });
                    if let Err(err) = state.display_handle.insert_client(stream, data) {
                        tracing::warn!(?err, "failed to add Wayland client");
                    }
                })?;
                name
            }
        };
        loop_handle.insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, state| {
            let _step = crate::stall::step("Wayland clients");
            // Safety: the display is never dropped while the loop runs.
            unsafe { display.get_mut().dispatch_clients(state)? };
            Ok(PostAction::Continue)
        })?;
        Ok(name)
    }

    /// Runs after every event loop iteration.
    pub fn after_dispatch(&mut self) {
        let _step = crate::stall::step("the work after the events");
        self.loop_turns += 1;
        self.clear_blockers();
        self.next_ipc_turn();
        if self.watchdog.as_ref().is_some_and(|w| w.take_ended()) {
            self.show_message("Xwayland stopped answering, so ri3 ended it to go on. X11 apps lost their windows.");
        }
        self.manage_new_toplevels();
        let effects = self.tree.take_effects();
        if !effects.is_empty() {
            self.apply_effects(effects);
            self.apply_layout();
        }
        self.flush_tree_events();
        self.continue_handover();
        self.lock_sync_outputs();
        self.update_idle_inhibit();
        if std::mem::take(&mut self.needs_refresh) || self.needs_redraw || self.layout_changed || self.hidden_frames_dirty {
            self.space.refresh();
            // Only now does smithay know whether a moved window is on a dark output.
            if std::mem::take(&mut self.hidden_frames_dirty) {
                self.arm_hidden_frames();
            }
            if !self.active_popups.is_empty() {
                self.popups.cleanup();
                self.active_popups.retain(|s| s.is_alive());
            }
        }
        self.finish_popup_grab();
        self.update_drag();
        self.update_toplevel_drag();
        self.update_input_method();
        if self.agent_name.is_some() {
            self.agent_after_dispatch();
        }
        self.update_shortcuts();
        self.update_surfaces_above();
        let scene_pending = self.needs_redraw || !self.damaged_outputs.is_empty();
        let cursor_pending = self.cursor_image_dirty || !self.cursor_damaged_outputs.is_empty();
        // Configures, the keyboard focus and frame callbacks go out before drawing, so that clients draw their answers
        // meanwhile, in time for the frame after a short wait, or for the next one. Not for commits alone: what they
        // queued is the buffers given back (`wl_buffer.release`), which go out with the frame callbacks of the frame
        // drawn now (or at the end of this turn if it waits): one message to the client (and a turn of ri3-session)
        // instead of two for each picture of a video.
        if (self.needs_redraw || self.layout_changed)
            && let Err(err) = self.display_handle.flush_clients()
        {
            tracing::warn!(?err, "failed to flush clients");
        }
        if scene_pending || cursor_pending {
            if scene_pending || self.prompts.color_picker().is_some() {
                self.update_glass();
            }
            if scene_pending || (cursor_pending && self.screencast.shows_cursor()) {
                self.damage_casts();
            }
            match &mut self.backend {
                Backend::Udev(_) => {}
                Backend::Winit(b) => {
                    self.damaged_outputs.clear();
                    self.cursor_damaged_outputs.clear();
                    self.cursor_image_dirty = false;
                    if scene_pending {
                        b.request_redraw();
                    }
                }
                Backend::Headless(_) | Backend::Nested(_) => {
                    self.damaged_outputs.clear();
                    self.cursor_damaged_outputs.clear();
                    self.cursor_image_dirty = false;
                    if scene_pending {
                        self.schedule_render();
                    }
                }
            }
        }
        self.udev_render_pending();
        if let Backend::Nested(nested) = &self.backend {
            nested.flush();
        }
        if let Err(err) = self.display_handle.flush_clients() {
            tracing::warn!(?err, "failed to flush clients");
        }
        self.save_if_needed();
        self.wake_for_released_barriers();
    }

    pub fn scene(&mut self) -> (Scene<'_>, &mut Backend) {
        self.apply_put_off_layout();
        self.sync_portal_indicators();
        let pointer = self.seat.get_pointer().unwrap().current_location();
        let release_shm = self.backend.releases_shm_early();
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
                above: crate::above::surfaces(&self.drag, &self.input_method, pointer),
                prompts: Some(&mut self.prompts),
                release_shm,
            },
            &mut self.backend,
        )
    }

    /// Runs an i3 command string for the user (key bindings, `i3-msg`) and returns i3's per-command results.
    pub fn run_user_command(&mut self, input: &str) -> Vec<ri3_ipc::reply::CommandResult> {
        self.frame_clock.last_action = Some(crate::frames::frame_time());
        self.timings.cause(input);
        let outcome = self.tree.run_command_str(input, &Owner::User);
        self.apply_effects(outcome.effects);
        if outcome.tree_changed {
            self.apply_layout();
            self.save_at_once();
        }
        outcome.results
    }

    /// Delivers queued tree IPC events to subscribers in the order they occurred.
    pub fn flush_tree_events(&mut self) {
        for event in self.tree.take_events() {
            self.broadcast_json(event.event_type, &event.payload);
        }
    }

    /// Makes a binding mode of the config (or `default`) the active one and says so, for the bar.
    pub fn switch_mode(&mut self, name: String) {
        let pango = self.config.config.mode(&name).is_some_and(|m| m.pango_markup);
        self.binding_mode = name.clone();
        #[derive(serde::Serialize)]
        struct ModeEvent<'a> {
            change: &'a str,
            pango_markup: bool,
        }
        self.broadcast_with(ri3_ipc::EventType::Mode, || ModeEvent { change: &name, pango_markup: pango });
    }

    /// Carries out what commands asked the compositor to do.
    pub fn apply_effects(&mut self, effects: Vec<ri3_tree::Effect>) {
        use ri3_tree::Effect;
        for effect in effects {
            match effect {
                Effect::Exec { command, .. } => self.spawn(&command),
                Effect::Kill { window, mode } => self.kill_window(window, mode),
                Effect::Mode { name } => {
                    if name == "default" || self.config.config.mode(&name).is_some() {
                        // The `mode` IPC event was already queued in command order by `ri3-tree`.
                        self.binding_mode = name;
                    } else {
                        tracing::warn!(%name, "no such binding mode");
                    }
                }
                Effect::Exit if self.agent.supervisor.is_some() => self.end_session(),
                Effect::Exit => {
                    self.flush_tree_events();
                    self.sync_xdg_sessions();
                    self.session_management.save_if_dirty();
                    self.broadcast_json(ri3_ipc::EventType::Shutdown, br#"{"change":"exit"}"#);
                    self.sessions.stop_all();
                    self.loop_signal.stop();
                }
                Effect::Reload => {
                    self.flush_tree_events();
                    self.reload_config();
                }
                Effect::Restart => {
                    self.flush_tree_events();
                    self.restart();
                }
                Effect::Bar { command } => self.bar_command(&command),
                Effect::WarpPointer { x, y } => self.warp_pointer(x, y),
                Effect::OutputPower { output, power } => self.output_power_command(&output, power),
                Effect::ShortcutsInhibitor { window, enable } => {
                    self.shortcuts.decide(window, enable);
                    self.save_soon();
                }
                Effect::NightLight { action, kelvin } => self.night_light_command(action, kelvin),
                Effect::StayAwake { action } => self.stay_awake_command(action),
                Effect::AppShortcut { app_id, shortcut } => {
                    self.press_shortcut(&app_id, &shortcut, self.app_shortcuts.running());
                }
            }
        }
    }

    pub fn kill_window(&mut self, id: ri3_tree::WindowId, mode: ri3_config::command::KillMode) {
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

    /// Marks one output as needing a redraw without waking unrelated monitors.
    pub fn damage_output(&mut self, output: smithay::output::Output) {
        if !self.damaged_outputs.contains(&output) {
            self.damaged_outputs.push(output);
        }
    }

    /// Marks outputs within `margin` logical pixels of `pos` as having pointer movement only
    /// (allowing the udev backend to update the hardware cursor plane without redrawing the scene).
    pub fn damage_cursor_near(&mut self, pos: Point<f64, Logical>, margin: f64) {
        for output in self.space.outputs() {
            // Already to be drawn: a mouse of 1000 Hz moves the cursor about 16 times a frame.
            if self.cursor_damaged_outputs.contains(output) {
                continue;
            }
            let near = self.space.output_geometry(output).is_some_and(|g| {
                let g = g.to_f64();
                pos.x >= g.loc.x - margin
                    && pos.x <= g.loc.x + g.size.w + margin
                    && pos.y >= g.loc.y - margin
                    && pos.y <= g.loc.y + g.size.h + margin
            });
            if near {
                self.cursor_damaged_outputs.push(output.clone());
            }
        }
    }

    pub fn warp_pointer(&mut self, x: i32, y: i32) {
        let pointer = self.seat.get_pointer().unwrap();
        let previous = pointer.current_location();
        let location = Point::from((x as f64, y as f64));
        let under = self.pointer_target_under(location);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let time = smithay::backend::input::InputTime::now();
        pointer.motion(self, under, &smithay::input::pointer::MotionEvent { location, serial, time });
        pointer.frame(self);
        self.tree.set_pointer_position(&Owner::User, x, y);
        self.toplevel_drag_motion(location);
        if self.drag.has_icon() {
            self.needs_redraw = true;
        } else if self.draws_pointer() {
            self.damage_cursor_near(previous, 64.0);
            self.damage_cursor_near(location, 64.0);
        }
        self.prompt_motion(location);
    }

    /// Starts `command` in the session environment (with our Xwayland as `DISPLAY`), directly when it uses no shell
    /// features and through `sh -c` otherwise.
    pub fn spawn(&self, command: &str) {
        if let Some(argv) = crate::environment::simple_command(command)
            && let Ok(child) = self.session_program(std::path::Path::new(&argv[0])).args(&argv[1..]).spawn()
        {
            self.reap(child);
            return;
        }
        match self.session_command(command).spawn() {
            Ok(child) => self.reap(child),
            Err(err) => tracing::warn!(%command, ?err, "failed to spawn"),
        }
    }

    /// Reaps `child` once it exits so it never lingers as a zombie, without starting a thread per spawn.
    fn reap(&self, child: std::process::Child) {
        use std::cell::RefCell;
        use std::rc::Rc;
        use smithay::reexports::rustix::process::{Pid, PidfdFlags, pidfd_open};

        let slot = Rc::new(RefCell::new(Some(child)));
        let pid = Pid::from_child(slot.borrow().as_ref().unwrap());
        if let Ok(pidfd) = pidfd_open(pid, PidfdFlags::NONBLOCK) {
            let slot_cb = Rc::clone(&slot);
            if self
                .loop_handle
                .insert_source(Generic::new(pidfd, Interest::READ, Mode::OneShot), move |_, _, _| {
                    if let Some(mut child) = slot_cb.borrow_mut().take() {
                        let _ = child.wait();
                    }
                    Ok(PostAction::Remove)
                })
                .is_ok()
            {
                return;
            }
        }
        if let Some(mut child) = slot.borrow_mut().take() {
            drop(std::thread::spawn(move || child.wait()));
        }
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        if let Some(hit) = self.lock_surface_under(pos) {
            return hit;
        }
        if self.prompts.is_open() || self.is_capturing_capability(crate::eis::DEV_POINTER) {
            return None;
        }
        if let Some(hit) = self.input_method.popup_under(pos) {
            return Some(hit);
        }
        if let Some(hit) = self.layer_surface_under(pos, true) {
            return Some(hit);
        }
        let dragged = self.toplevel_drag.attached_surface();
        let all_kinds = if self.active_popups.is_empty() {
            WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE
        } else {
            WindowSurfaceType::ALL
        };
        let px = pos.x.floor() as i32;
        let py = pos.y.floor() as i32;
        let under = self.space.elements().rev().find_map(|window| {
            if let Some(dragged) = dragged
                && window.toplevel().is_some_and(|t| t.wl_surface() == dragged)
            {
                return None;
            }
            let geometry = window.geometry();
            let location = self.space.element_location(window)? - geometry.loc;
            // The windows in the space are those the layout on screen shows.
            let place = Windows::id_of(window).and_then(|id| self.layouts.shown_rect(id));
            debug_assert_eq!(
                place,
                Windows::id_of(window).and_then(|id| self.layouts.current().placement(id).map(|p| p.rect)),
                "a window in the space is not where the layout on screen has it"
            );
            let outside = |r: &Rect| !r.contains(px, py);
            // What `is_cut_off` looks at, with the geometry already at hand for a Wayland window.
            let cut_off = |place: Rect| match window.x11_surface() {
                Some(_) => is_cut_off(window, place),
                None => geometry.size.w > place.width || geometry.size.h > place.height,
            };
            let kinds = match place.filter(outside) {
                Some(place) if cut_off(place) => {
                    let k = all_kinds - WindowSurfaceType::TOPLEVEL;
                    if !k.contains(WindowSurfaceType::POPUP) {
                        return None;
                    }
                    k
                }
                _ => all_kinds,
            };
            window.surface_under(pos - location.to_f64(), kinds).map(|(s, p)| (s, (p + location).to_f64()))
        });
        under.or_else(|| self.layer_surface_under(pos, false))
    }
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// The connection's number at `ri3-session`, which outlives this ri3.
    pub keeper_id: Option<u64>,
    pub origin: crate::security::Origin,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
