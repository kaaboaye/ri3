//! The compositor state shared by all handlers.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::desktop::{PopupManager, Space, Window, WindowSurfaceType};
use smithay::input::{Seat, SeatState};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction};
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Display, DisplayHandle};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::socket::ListeningSocketSource;

use ri3_tree::{Owner, Rect, Settings, Tree};

use crate::backend::Backend;
use crate::render::{Colors, Decorations, Scene};
use crate::windows::Windows;
use crate::{BackendKind, Options};

pub struct Ri3 {
    pub start_time: Instant,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Ri3>,
    pub loop_signal: LoopSignal,
    /// Name of our Wayland socket, given to clients as `WAYLAND_DISPLAY`.
    pub socket_name: OsString,
    /// Path of the i3 IPC socket, given to clients as `I3SOCK`.
    pub ipc_socket: PathBuf,

    pub space: Space<Window>,
    pub popups: PopupManager,
    pub backend: Backend,
    pub tree: Tree,
    pub windows: Windows,
    pub decorations: Decorations,
    pub colors: Colors,
    /// Something changed since the last frame.
    pub needs_redraw: bool,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    #[expect(dead_code, reason = "owns the protocol global")]
    pub xdg_decoration_state: XdgDecorationState,
    pub shm_state: ShmState,
    #[expect(dead_code, reason = "owns the protocol global")]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Ri3>,
    pub data_device_state: DataDeviceState,
    pub seat: Seat<Ri3>,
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
        let shm_state = ShmState::new::<Ri3>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Ri3>(&dh);
        let data_device_state = DataDeviceState::new::<Ri3>(&dh);
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        seat.add_keyboard(Default::default(), 600, 25)?;
        seat.add_pointer();

        let socket_name = Self::listen_wayland(display, &loop_handle)?;
        let ipc_socket = crate::ipc::listen(&loop_handle)?;

        let mut space = Space::default();
        let backend = match options.backend {
            BackendKind::Headless => Backend::Headless(crate::backend::headless::Headless::new(
                &dh,
                &mut space,
                &options.headless_outputs,
            )?),
            BackendKind::Winit => Backend::Winit(crate::backend::winit::init(&dh, &loop_handle, &mut space)?),
        };

        // Headless outputs have no vblank: drive frames from a timer.
        if let Backend::Headless(_) = backend {
            loop_handle.insert_source(Timer::immediate(), |_, _, state| {
                state.render();
                TimeoutAction::ToDuration(Duration::from_millis(16))
            })?;
        }

        // The tree mirrors the backend's outputs.
        let mut tree = Tree::new(Settings::default());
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
            start_time: Instant::now(),
            display_handle: dh,
            loop_handle,
            loop_signal: event_loop.get_signal(),
            socket_name,
            ipc_socket,
            space,
            popups: PopupManager::default(),
            backend,
            tree,
            windows: Windows::default(),
            decorations: Decorations::default(),
            colors: Colors::default(),
            needs_redraw: true,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            seat,
        })
    }

    fn listen_wayland(
        display: Display<Ri3>,
        loop_handle: &LoopHandle<'static, Ri3>,
    ) -> Result<OsString, Box<dyn std::error::Error>> {
        let socket = ListeningSocketSource::new_auto()?;
        let name = socket.socket_name().to_os_string();
        loop_handle.insert_source(socket, |stream, _, state| {
            if let Err(err) = state.display_handle.insert_client(stream, Arc::new(ClientState::default())) {
                tracing::warn!(?err, "failed to add Wayland client");
            }
        })?;
        loop_handle.insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, state| {
            // Safety: the display is never dropped while the loop runs.
            unsafe { display.get_mut().dispatch_clients(state)? };
            Ok(PostAction::Continue)
        })?;
        Ok(name)
    }

    /// Runs after every event loop iteration.
    pub fn after_dispatch(&mut self) {
        self.space.refresh();
        self.popups.cleanup();
        if let Err(err) = self.display_handle.flush_clients() {
            tracing::warn!(?err, "failed to flush clients");
        }
    }

    pub fn scene(&mut self) -> (Scene<'_>, &mut Backend) {
        (
            Scene { tree: &self.tree, windows: &self.windows, decorations: &mut self.decorations, colors: &self.colors },
            &mut self.backend,
        )
    }

    /// Renders all outputs and sends frame callbacks.
    pub fn render(&mut self) {
        let (mut scene, backend) = self.scene();
        backend.render(&mut scene);
        self.needs_redraw = false;
        let elapsed = self.start_time.elapsed();
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            for window in self.space.elements() {
                window.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
            }
        }
        // Hidden windows (other workspaces, background tabs) still get frame callbacks, throttled to the
        // same rate, so clients never block waiting for one.
        if let Some(output) = self.space.outputs().next().cloned() {
            for window in self.windows.all() {
                if self.space.element_location(window).is_none() {
                    window.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| None);
                }
            }
        }
    }

    /// Starts `command` through `sh -c` in the session environment.
    pub fn spawn(&self, command: &str) {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(command)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "ri3")
            .env(ri3_ipc::SOCKET_ENV, &self.ipc_socket)
            .env(ri3_ipc::RI3_SOCKET_ENV, &self.ipc_socket)
            .env_remove("DISPLAY");
        match cmd.spawn() {
            // Reap it in the background so it never lingers as a zombie.
            Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
            Err(err) => tracing::warn!(%command, ?err, "failed to spawn"),
        }
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        self.space.element_under(pos).and_then(|(window, location)| {
            window
                .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, p)| (s, (p + location).to_f64()))
        })
    }
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
