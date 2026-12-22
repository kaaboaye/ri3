//! Xwayland: X11 apps as windows of the i3 tree.
//!
//! Every ri3 (the user's and each agent session) starts its own Xwayland at startup rather than on first use.
//! It costs a few milliseconds and megabytes, and in exchange `DISPLAY` is valid for the very first `exec` of
//! the config, as i3 users expect: smithay creates the X11 sockets synchronously when it spawns Xwayland, and
//! Xwayland only accepts clients once our window manager owns `WM_S0`, so an X11 app started before Xwayland is
//! ready just waits in the socket's backlog. Nothing has to be queued in ri3.
//!
//! The window manager side follows i3: normal windows are managed through the tree, with their X11 properties
//! mapped onto [`WindowInfo`] (so `for_window`, `assign` and criteria see `WM_CLASS`, `WM_WINDOW_ROLE`,
//! `_NET_WM_WINDOW_TYPE`, …); tiled windows get the tree's geometry, floating ones may move and resize
//! themselves, and override-redirect windows (menus, tooltips) are not managed but drawn on top at their own
//! position.

use std::cell::Cell;
use std::os::fd::AsFd;
use std::os::unix::io::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ri3_config::command::KillMode;
use ri3_keeper::x11::{Impatient, asking, connect};
use ri3_tree::{ConId, Rect, ReservedEdges, WindowInfo};
use smithay::backend::renderer::buffer_dimensions;
use smithay::backend::renderer::element::AsRenderElements;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::{ImportAll, Renderer};
use smithay::desktop::Window;
use smithay::desktop::space::RenderZindex;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle};
use smithay::reexports::x11rb::connection::Connection as _;
use smithay::reexports::x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, PropMode};
use smithay::reexports::x11rb::rust_connection::RustConnection;
use smithay::utils::{Logical, Rectangle, Scale, Size};
use smithay::wayland::compositor::{BufferAssignment, SurfaceAttributes, add_pre_commit_hook, with_states};
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::selection::data_device::{
    clear_data_device_selection, current_data_device_selection_userdata, request_data_device_client_selection,
    set_data_device_selection,
};
use smithay::wayland::selection::primary_selection::{
    clear_primary_selection, current_primary_selection_userdata, request_primary_client_selection,
    set_primary_selection,
};
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::{Reorder, ResizeEdge, SpaceAssignment, WmWindowProperty, WmWindowType, XwmId};
use smithay::xwayland::{X11Surface, X11Wm, XWayland, XWaylandClientData, XWaylandEvent, XwmHandler};

use crate::focus::KeyboardFocusTarget;
use crate::render::Origin;
use crate::state::Ri3;
use crate::windows::Windows;

/// The Xwayland instance of this ri3 and its window manager.
pub struct XwaylandState {
    /// Not with `--no-xwayland`, which leaves the agent sessions this ri3 starts without X11 too.
    pub wanted: bool,
    pub shell_state: XWaylandShellState,
    pub wm: Option<X11Wm>,
    /// The X11 display number, set from the moment Xwayland is spawned (see the module docs).
    pub display: Option<u32>,
    /// Xwayland's Wayland connection, until the window manager takes it.
    client: Option<Client>,
    /// Our own connection, for what smithay's window manager does not track.
    pub conn: Option<XConnection>,
}

impl XwaylandState {
    pub fn new(dh: &DisplayHandle, wanted: bool) -> XwaylandState {
        let shell_state = XWaylandShellState::new::<Ri3>(dh);
        XwaylandState { wanted, shell_state, wm: None, display: None, client: None, conn: None }
    }
}

/// A second X11 connection for `WM_WINDOW_ROLE` and `WM_CLIENT_MACHINE` (which smithay does not read), for
/// `kill client` (`XKillClient`) and for what [`crate::ewmh`] does.
pub struct XConnection {
    pub conn: RustConnection<Impatient>,
    wm_window_role: Atom,
    net_wm_strut_partial: Atom,
    net_wm_window_type: Atom,
    net_wm_window_type_dock: Atom,
    net_wm_icon: Atom,
    pub ewmh: Option<crate::ewmh::Ewmh>,
    /// Requests to the window manager that came in and wait for [`Ri3::x11_messages`].
    messages: std::cell::RefCell<Vec<smithay::reexports::x11rb::protocol::xproto::ClientMessageEvent>>,
    /// Tells this connection from the next one, after Xwayland was started again.
    generation: u64,
}

impl XConnection {
    fn connect(display: u32) -> Result<XConnection, Box<dyn std::error::Error>> {
        static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let _asking = asking("a connection of ri3's own and its atoms");
        let conn = connect(display)?;
        let role = conn.intern_atom(false, b"WM_WINDOW_ROLE")?;
        let strut = conn.intern_atom(false, b"_NET_WM_STRUT_PARTIAL")?;
        let wtype = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE")?;
        let dock = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE_DOCK")?;
        let icon = conn.intern_atom(false, b"_NET_WM_ICON")?;
        let wm_window_role = role.reply()?.atom;
        let net_wm_strut_partial = strut.reply()?.atom;
        let net_wm_window_type = wtype.reply()?.atom;
        let net_wm_window_type_dock = dock.reply()?.atom;
        let net_wm_icon = icon.reply()?.atom;
        let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(XConnection {
            conn,
            wm_window_role,
            net_wm_strut_partial,
            net_wm_window_type,
            net_wm_window_type_dock,
            net_wm_icon,
            ewmh: None,
            messages: Default::default(),
            generation,
        })
    }

    pub fn take_messages(&self) -> Vec<smithay::reexports::x11rb::protocol::xproto::ClientMessageEvent> {
        self.drain();
        std::mem::take(&mut self.messages.borrow_mut())
    }

    /// Puts ri3's name where X11 programs like `wmctrl -m` look for the window manager's, instead of smithay's.
    fn set_window_manager_name(&self) -> Result<(), Box<dyn std::error::Error>> {
        let _asking = asking("where the window manager's name goes");
        let atom = |name: &[u8]| -> Result<Atom, Box<dyn std::error::Error>> {
            Ok(self.conn.intern_atom(false, name)?.reply()?.atom)
        };
        let root = self.conn.setup().roots.first().ok_or("no screen")?.root;
        let check = atom(b"_NET_SUPPORTING_WM_CHECK")?;
        let reply = self.conn.get_property(false, root, check, AtomEnum::WINDOW, 0, 1)?.reply()?;
        let window = reply.value32().and_then(|mut v| v.next()).ok_or("no window manager")?;
        let (name, utf8) = (atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
        self.conn.change_property(PropMode::REPLACE, window, name, utf8, 8, 3, b"ri3")?;
        self.conn.flush()?;
        Ok(())
    }

    /// Reads `_NET_WM_DESKTOP`, `WM_WINDOW_ROLE`, `WM_CLIENT_MACHINE`, `_NET_WM_STRUT_PARTIAL` and
    /// `_NET_WM_WINDOW_TYPE` in one round trip.
    fn window_properties(&self, window: u32) -> (Option<u32>, Option<String>, Option<String>, ReservedEdges, bool) {
        let _asking = asking("a new window's _NET_WM_DESKTOP, WM_WINDOW_ROLE, WM_CLIENT_MACHINE, strut and type");
        let desktop = self
            .ewmh
            .as_ref()
            .and_then(|e| self.conn.get_property(false, window, e.atoms._NET_WM_DESKTOP, AtomEnum::CARDINAL, 0, 1).ok());
        let role = self.conn.get_property(false, window, self.wm_window_role, AtomEnum::ANY, 0, 1024).ok();
        let machine = self.conn.get_property(false, window, AtomEnum::WM_CLIENT_MACHINE, AtomEnum::ANY, 0, 1024).ok();
        let strut = self.conn.get_property(false, window, self.net_wm_strut_partial, AtomEnum::CARDINAL, 0, 12).ok();
        let wtype = self.conn.get_property(false, window, self.net_wm_window_type, AtomEnum::ATOM, 0, 64).ok();
        let _ = self.conn.flush();
        let desktop = desktop.and_then(|c| c.reply().ok()).and_then(|r| r.value32()?.next());
        let decode = |reply: Option<smithay::reexports::x11rb::protocol::xproto::GetPropertyReply>| {
            let reply = reply?;
            if reply.format != 8 {
                return None;
            }
            let bytes = reply.value.split(|&b| b == 0).next().unwrap_or_default();
            Some(String::from_utf8_lossy(bytes).into_owned()).filter(|s| !s.is_empty())
        };
        let role = decode(role.and_then(|c| c.reply().ok()));
        let machine = decode(machine.and_then(|c| c.reply().ok()));
        let reserved = decode_strut(strut.and_then(|c| c.reply().ok()));
        let has_dock = wtype
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|mut v| v.any(|a| a == self.net_wm_window_type_dock)))
            .unwrap_or(false);
        self.drain();
        (desktop, role, machine, reserved, has_dock)
    }

    /// Reads `_NET_WM_STRUT_PARTIAL`.
    fn strut_partial(&self, window: u32) -> ReservedEdges {
        let _asking = asking("a dock's _NET_WM_STRUT_PARTIAL");
        let cookie = self.conn.get_property(false, window, self.net_wm_strut_partial, AtomEnum::CARDINAL, 0, 12);
        let reply = cookie.ok().and_then(|c| c.reply().ok());
        self.drain();
        decode_strut(reply)
    }

    /// A text property (`STRING` or `UTF8_STRING`); unset and empty are both `None`.
    fn text(&self, window: u32, property: Atom) -> Option<String> {
        let _asking = asking("a window's WM_WINDOW_ROLE or WM_CLIENT_MACHINE");
        let cookie = self.conn.get_property(false, window, property, AtomEnum::ANY, 0, 1024);
        let reply = cookie.ok().and_then(|c| c.reply().ok());
        self.drain();
        let reply = reply?;
        if reply.format != 8 {
            return None;
        }
        let bytes = reply.value.split(|&b| b == 0).next().unwrap_or_default();
        Some(String::from_utf8_lossy(bytes).into_owned()).filter(|s| !s.is_empty())
    }

    fn kill_client(&self, window: u32) {
        let _ = self.conn.kill_client(window);
        let _ = self.conn.flush();
        self.drain();
    }

    /// Keeps the requests that came in meanwhile and drops queued errors of requests whose replies nobody waits for, so
    /// they do not pile up.
    fn drain(&self) {
        crate::ewmh::read_events(&self.conn, &mut self.messages.borrow_mut());
    }
}

fn decode_strut(reply: Option<smithay::reexports::x11rb::protocol::xproto::GetPropertyReply>) -> ReservedEdges {
    let Some(reply) = reply else { return ReservedEdges::default() };
    let Some(mut vals) = reply.value32() else { return ReservedEdges::default() };
    let (Some(left), Some(right), Some(top), Some(bottom)) = (vals.next(), vals.next(), vals.next(), vals.next()) else {
        return ReservedEdges::default();
    };
    ReservedEdges { left, right, top, bottom }
}

fn non_empty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

/// i3's name for a window type; windows without one of the types i3 knows are `unknown`, like in i3.
fn window_type_name(window_type: Option<WmWindowType>) -> &'static str {
    match window_type {
        Some(WmWindowType::Normal) => "normal",
        Some(WmWindowType::Dialog) => "dialog",
        Some(WmWindowType::Utility) => "utility",
        Some(WmWindowType::Toolbar) => "toolbar",
        Some(WmWindowType::Splash) => "splash",
        Some(WmWindowType::Menu) => "menu",
        Some(WmWindowType::DropdownMenu) => "dropdown_menu",
        Some(WmWindowType::PopupMenu) => "popup_menu",
        Some(WmWindowType::Tooltip) => "tooltip",
        Some(WmWindowType::Notification) => "notification",
        _ => "unknown",
    }
}

fn size(s: Option<smithay::utils::Size<i32, Logical>>) -> Option<(i32, i32)> {
    s.filter(|s| s.w > 0 || s.h > 0).map(|s| (s.w, s.h))
}

/// Urgency like i3: the `WM_HINTS` urgency flag or `_NET_WM_STATE_DEMANDS_ATTENTION`.
fn is_urgent(surface: &X11Surface) -> bool {
    surface.hints().is_some_and(|h| h.urgent) || surface.demands_attention()
}

/// How long a window that supports `_NET_WM_SYNC_REQUEST` may take to draw a new size before Xwayland shows what it
/// has. Until then its old contents stay, cut off or continued at the edge (see `crate::render::push_window`). A window
/// that took longer is not waited for until it answers again (see [`waits_for_sync`]).
const SYNC_TIMEOUT: Duration = Duration::from_millis(500);

/// Whether Xwayland shows a new size of `surface` only once the app said it has drawn it (`_NET_WM_SYNC_REQUEST`). Not
/// for an app that did not say so within [`SYNC_TIMEOUT`] the last time, until it answers again (late, or a later
/// request): one that never answers would stay at its old size for that long at every resize. Its commits are held
/// back as those of an app without sync requests are, a few milliseconds at most (see `crate::layout`).
pub fn waits_for_sync(surface: &X11Surface) -> bool {
    surface.sync_request_supported() && !surface.sync_request_missed()
}

/// Marks the `wl_surface` of a managed X11 window (as opposed to an override-redirect menu or tooltip), so
/// destroying or clearing it does not trigger a redraw before the layout without it is ready.
struct ManagedX11;

fn mark_managed_x11(surface: &WlSurface) {
    with_states(surface, |states| {
        states.data_map.insert_if_missing(|| ManagedX11);
    });
}

/// Whether `surface` belongs (or belonged) to a managed X11 window.
pub fn is_managed_x11(surface: &WlSurface) -> bool {
    with_states(surface, |states| states.data_map.get::<ManagedX11>().is_some())
}

/// The sizes a managed X11 window was asked for, numbered like the configures of Wayland windows, so that layouts can
/// wait for it (see `crate::layout`).
#[derive(Default)]
struct Asked {
    serial: Cell<u32>,
    size: Cell<Option<Size<i32, Logical>>>,
    /// The last serial the window answered.
    answered: Cell<Option<u32>>,
}

fn asked(surface: &X11Surface) -> &Asked {
    surface.user_data().insert_if_missing(Asked::default);
    surface.user_data().get::<Asked>().expect("just inserted")
}

/// The geometry a window has or will have once it answered a sync request (smithay holds back the next one meanwhile).
fn latest_configure(surface: &X11Surface) -> Rectangle<i32, Logical> {
    surface.buffered_configure().or(surface.pending_configure()).unwrap_or(surface.last_configure())
}

/// Whether configuring `surface` to `rect` changes its size.
pub fn will_resize(surface: &X11Surface, rect: Rect) -> bool {
    rect.width > 0 && rect.height > 0 && latest_configure(surface).size != (rect.width, rect.height).into()
}

/// Whether Xwayland draws `surface` on the GPU (glamor): the last buffer it committed is a dmabuf.
pub fn draws_on_gpu(surface: &X11Surface) -> bool {
    use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
    use smithay::backend::renderer::{BufferType, buffer_type};
    let Some(wl) = surface.wl_surface() else { return false };
    with_states(&wl, |states| {
        let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else { return false };
        data.lock().unwrap().buffer().is_some_and(|b| matches!(buffer_type(b), Some(BufferType::Dma)))
    })
}

/// What [`configure`] asked an X11 window for.
pub struct Configured {
    pub serial: u32,
    /// It was asked for a new size (or its first one).
    pub resized: bool,
    /// It gained or lost the focus.
    pub focus: bool,
}

/// Pushes the tree's layout to a managed X11 window. Configures are only sent when something changed: X11
/// configures are not idempotent like Wayland's pending state. Returns a serial if it asked for a new size or focus,
/// which the window answers with a buffer of that size (see [`Ri3::before_x11_commit`]).
///
/// A window that supports `_NET_WM_SYNC_REQUEST` (GTK, Qt, Chromium, Firefox) is asked to say when it has drawn its
/// new size, and Xwayland shows nothing of it before that: it would be the new part of the window without anything
/// drawn in it yet, black or garbage for apps without a background of their own. Windows nobody sees are not asked,
/// some apps do not draw then. One that did not answer in time is still asked, but not waited for (see
/// [`waits_for_sync`]).
pub fn configure(
    surface: &X11Surface,
    rect: Rect,
    visible: bool,
    hidden: bool,
    fullscreen: bool,
    activated: bool,
) -> Option<Configured> {
    let mut resized = false;
    if rect.width > 0 && rect.height > 0 {
        let geometry = Rectangle::new((rect.x, rect.y).into(), (rect.width, rect.height).into());
        let latest = latest_configure(surface);
        if latest != geometry {
            let _ = if visible && surface.sync_request_supported() {
                surface.configure_with_sync(geometry, Some(SYNC_TIMEOUT))
            } else {
                surface.configure(geometry)
            };
        }
        let asked = asked(surface);
        if latest.size != geometry.size || asked.size.get().is_none() {
            asked.size.set(Some(geometry.size));
            resized = true;
        }
    }
    if surface.is_fullscreen() != fullscreen {
        let _ = surface.set_fullscreen(fullscreen);
    }
    let focus = surface.is_activated() != activated;
    if focus {
        let _ = surface.set_activated(activated);
    }
    // i3 marks windows on hidden workspaces and in background tabs as hidden, never dock clients.
    if surface.is_hidden() != hidden {
        let _ = surface.set_hidden(hidden);
    }
    if resized || focus {
        let asked = asked(surface);
        let serial = asked.serial.get().wrapping_add(1);
        asked.serial.set(serial);
        Some(Configured { serial, resized, focus })
    } else {
        None
    }
}

/// Override-redirect windows that overlap `output` (in global coordinates), front to back, as the output at `origin`
/// shows them.
pub fn unmanaged_elements<R>(
    windows: &Windows,
    renderer: &mut R,
    output: Rect,
    origin: Origin,
) -> Vec<WaylandSurfaceRenderElement<R>>
where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let mut elements = Vec::new();
    for window in windows.unmanaged.iter().rev() {
        let Some(surface) = window.x11_surface() else { continue };
        let loc = surface.last_configure().loc;
        let size = surface.bbox().size;
        let overlaps = loc.x < output.x + output.width
            && loc.x + size.w > output.x
            && loc.y < output.y + output.height
            && loc.y + size.h > output.y;
        if overlaps {
            let (at, scale) = (origin.point(loc.x, loc.y), Scale::from(origin.scale));
            elements.extend(window.render_elements::<WaylandSurfaceRenderElement<R>>(renderer, at, scale, 1.0));
        }
    }
    elements
}

/// Makes sure the X11 socket directory exists (containers often lack it); Xorg and wlroots do the same.
fn ensure_socket_dir() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::path::Path::new("/tmp/.X11-unix");
    if !dir.exists() && std::fs::create_dir(dir).is_ok() {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777));
    }
}

impl Ri3 {
    /// Spawns Xwayland; children get its `DISPLAY` from now on (see the module docs).
    pub fn start_xwayland(&mut self) {
        if let Some(keeper) = &self.keeper {
            // ri3-session starts it for the first X11 app.
            self.xwayland.display = keeper.x11_display;
            return;
        }
        ensure_socket_dir();
        let spawned = XWayland::spawn(
            &self.display_handle,
            None,
            std::iter::empty::<(String, String)>(),
            std::iter::empty::<String>(),
            true,
            Stdio::null(),
            Stdio::null(),
            |_| (),
        );
        let (xwayland, client) = match spawned {
            Ok(x) => x,
            Err(err) => {
                tracing::warn!(?err, "could not start Xwayland; X11 apps will not run");
                return;
            }
        };
        let display_number = xwayland.display_number();
        let inserted = self.loop_handle.insert_source(xwayland, move |event, _, state| match event {
            XWaylandEvent::Ready { x11_socket, display_number } => {
                state.xwayland_ready(x11_socket, display_number, client.clone())
            }
            XWaylandEvent::Error => {
                tracing::warn!("Xwayland exited during startup; X11 apps will not run");
                state.xwayland.display = None;
            }
        });
        match inserted {
            Ok(_) => {
                self.xwayland.display = Some(display_number);
                tracing::info!(display = format!(":{display_number}"), "starting Xwayland");
            }
            Err(err) => tracing::warn!(?err, "could not watch Xwayland"),
        }
    }

    /// `ri3-session` runs the real Xwayland. Gives it a Wayland socket backed by an [`XWaylandClientData`] client
    /// directly instead of spawning a stand-in `Xwayland` child (which exited immediately and stayed defunct until
    /// Xwayland disconnected).
    pub fn make_place_for_xwayland(&mut self, directory: &str) {
        let mut attach = || -> std::io::Result<Client> {
            let (mine, theirs) = UnixStream::pair()?;
            let keeper = UnixStream::connect(Path::new(directory).join("socket"))?;
            ri3_keeper::control::send(keeper.as_fd(), "xwayland", Some(&OwnedFd::from(theirs)))?;
            self.display_handle.insert_client(mine, Arc::new(XWaylandClientData::new_external(|_| ())))
        };
        match attach() {
            Ok(client) => self.xwayland.client = Some(client),
            Err(err) => tracing::warn!(?err, "could not make a client for Xwayland"),
        }
    }

    /// Becomes the window manager on a connection to the Xwayland of `ri3-session`.
    pub fn manage_xwayland(&mut self, socket: UnixStream) -> bool {
        let (Some(client), Some(display)) = (self.xwayland.client.take(), self.xwayland.display) else { return false };
        self.xwayland_ready(socket, display, client);
        self.xwayland.wm.is_some()
    }

    fn xwayland_ready(&mut self, socket: UnixStream, display_number: u32, client: Client) {
        let _step = crate::stall::step("becoming the X11 window manager");
        if let Some(watchdog) = &self.watchdog {
            watchdog.watch_x11(display_number);
        }
        match X11Wm::start_wm(self.loop_handle.clone(), &self.display_handle, socket, client) {
            Ok(wm) => self.xwayland.wm = Some(wm),
            Err(err) => {
                tracing::warn!(?err, "could not start the X11 window manager; X11 apps will not run");
                self.xwayland.display = None;
                return;
            }
        }
        // Xwayland accepts clients now that the window manager owns WM_S0, so this does not block for long.
        match XConnection::connect(display_number) {
            Ok(mut conn) => {
                if let Err(err) = conn.set_window_manager_name() {
                    tracing::debug!(?err, "X11 programs see another name for the window manager");
                }
                let sync = self.xwayland.wm.as_ref().is_some_and(|wm| wm.sync_supported());
                match crate::ewmh::Ewmh::new(&conn.conn, sync) {
                    Ok(ewmh) => conn.ewmh = Some(ewmh),
                    Err(err) => tracing::warn!(?err, "X11 pagers, wmctrl and xdotool get no answers"),
                }
                self.listen_to_x11(&conn);
                self.icons.set_x11_display(Some((display_number, conn.generation)));
                self.xwayland.conn = Some(conn);
                self.update_ewmh();
                // X11 windows have icons of their own, which come through this connection.
                if self.handover.is_some() {
                    self.load_title_icons();
                }
            }
            Err(err) => tracing::warn!(?err, "no second X11 connection: no window_role, machine, `kill client`"),
        }
        tracing::info!(display = format!(":{display_number}"), "Xwayland is ready");
    }

    /// Reads what comes in on the second connection: requests that smithay's window manager does not answer.
    fn listen_to_x11(&self, x: &XConnection) {
        use smithay::reexports::calloop::generic::Generic;
        use smithay::reexports::calloop::{Interest, Mode, PostAction};
        use std::os::fd::AsFd;
        let Ok(fd) = x.conn.stream().as_fd().try_clone_to_owned() else { return };
        let generation = x.generation;
        let source = Generic::new(fd, Interest::READ, Mode::Level);
        let inserted = self.loop_handle.insert_source(source, move |_, _, state| {
            let _step = crate::stall::step("X11 requests to the window manager");
            let Some(x) = state.xwayland.conn.as_ref().filter(|x| x.generation == generation) else {
                return Ok(PostAction::Remove);
            };
            x.drain();
            state.x11_messages();
            Ok(PostAction::Continue)
        });
        if let Err(err) = inserted {
            tracing::warn!(?err, "cannot hear X11 requests to the window manager");
        }
    }

    /// Runs before a commit of an X11 window's surface is applied. A buffer of the size the window was asked for last
    /// answers that configure, X11 has nothing else for it: Xwayland holds back commits while the window manager
    /// resizes a window, and until it has drawn its new size if it supports sync requests.
    fn before_x11_commit(&mut self, surface: &WlSurface) {
        let Some(window) = self.windows.find_by_surface(surface) else { return };
        let (Some(id), Some(x11)) = (Windows::id_of(&window), window.x11_surface()) else { return };
        let (drawn, removed, damaged) = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let pending = attributes.pending();
            let damaged = !pending.damage.is_empty();
            match &pending.buffer {
                Some(BufferAssignment::Removed) => (None, true, damaged),
                Some(BufferAssignment::NewBuffer(buffer)) => {
                    let size = buffer_dimensions(buffer)
                        .map(|d| d.to_logical(pending.buffer_scale, pending.buffer_transform.into()));
                    (size, false, damaged)
                }
                None => (None, false, damaged),
            }
        });
        if removed {
            self.keep_contents(&window);
            return;
        }
        if drawn.is_some() {
            self.closing.remove(id);
        }
        let asked = asked(x11);
        let Some(size) = asked.size.get() else { return };
        let matches_size = drawn == Some(size) || (drawn.is_none() && damaged && x11.bbox().size == size);
        let serial = asked.serial.get();
        // Only the first answer says how quick the window is, but while a layout waits all are held back.
        if matches_size {
            self.answered_focus(id, serial);
            if asked.answered.replace(Some(serial)) != Some(serial) || !self.layouts.is_settled() {
                self.x11_window_answered(id, serial, surface);
            }
        }
    }

    /// The tree container of a managed X11 window.
    pub(crate) fn x11_con(&self, surface: &X11Surface) -> Option<ConId> {
        self.windows.find_x11(surface).and_then(|w| Windows::id_of(&w)).and_then(|id| self.tree.find_window(id))
    }

    /// Runs a command on one container as its owner, like a `for_window` rule would.
    pub fn run_on_con(&mut self, con: ConId, command: &str) {
        let owner = self.tree.get(con).owner.clone();
        let outcome = self.tree.run_command_str(&format!("[con_id={}] {command}", con.0), &owner);
        self.apply_effects(outcome.effects);
        self.apply_layout();
    }

    fn x11_text(&self, surface: &X11Surface, property: impl FnOnce(&XConnection) -> Atom) -> Option<String> {
        let conn = self.xwayland.conn.as_ref()?;
        conn.text(surface.window_id(), property(conn))
    }

    /// What the tree needs to know about an X11 window (i3's `manage_window` reads the same properties).
    fn x11_window_info(&self, surface: &X11Surface) -> WindowInfo {
        let geometry = surface.last_configure();
        let (desktop, window_role, machine, reserved, has_dock) = self
            .xwayland
            .conn
            .as_ref()
            .map(|x| x.window_properties(surface.window_id()))
            .unwrap_or((None, None, None, ReservedEdges::default(), false));
        // Like i3: on the monitor it covers, for presentations on a second monitor (LibreOffice Impress).
        let fullscreen_output = surface.is_fullscreen().then(|| {
            let outputs = self.space.outputs();
            outputs.filter(|o| self.space.output_geometry(o) == Some(geometry)).map(|o| o.name()).next()
        });
        let is_dock = has_dock || surface.window_type() == Some(WmWindowType::Dock);
        WindowInfo {
            class: non_empty(surface.class()),
            instance: non_empty(surface.instance()),
            title: non_empty(surface.title()),
            window_role,
            window_type: Some(window_type_name(surface.window_type()).into()),
            machine,
            transient_for: self.x11_transient_for(surface),
            transient: surface.is_transient_for().is_some(),
            urgent: is_urgent(surface),
            min_size: size(surface.min_size()),
            max_size: size(surface.max_size()),
            fullscreen: surface.is_fullscreen(),
            fullscreen_output: fullscreen_output.flatten(),
            desktop,
            sticky: surface.is_sticky(),
            modal: surface.is_modal(),
            requested_size: size(Some(geometry.size)),
            requested_pos: Some((geometry.loc.x, geometry.loc.y)),
            is_dock,
            reserved,
            pid: surface.pid(),
            x11_id: Some(surface.window_id()),
            ..Default::default()
        }
    }

    pub(crate) fn x11_transient_for(&self, surface: &X11Surface) -> Option<ri3_tree::WindowId> {
        let parent = surface.is_transient_for()?;
        self.windows.all().find(|w| w.x11_surface().is_some_and(|s| s.window_id() == parent)).and_then(Windows::id_of)
    }

    /// A window asked to be mapped: put it into the tree, give it its place and map it there (like i3 does), so it
    /// draws at its real size from the start and can take input focus when `apply_layout` follows.
    fn manage_x11(&mut self, surface: X11Surface) {
        if self.windows.find_x11(&surface).is_some() {
            return;
        }
        let info = self.x11_window_info(&surface);
        if let Some(wl) = surface.wl_surface() {
            mark_managed_x11(&wl);
        }
        self.manage_window(Window::new_x11_window(surface), info);
    }

    /// Configures a new X11 window to its container's geometry while still unmapped, then maps it. Returns `false` if
    /// mapping failed and the window was dropped.
    pub(crate) fn map_x11_in_place(&mut self, id: ri3_tree::WindowId, con: ConId, hold_commits: bool) -> bool {
        let Some(x11) = self.windows.get(id).and_then(|w| w.x11_surface()).cloned() else { return true };
        let usable = self.usable_areas();
        self.tree.render(&usable);
        let c = self.tree.get(con);
        let rect = Rect::new(c.rect.x + c.window_rect.x, c.rect.y + c.window_rect.y, c.window_rect.width, c.window_rect.height);
        let output = self.tree.output_of(con).map(|o| self.tree.get(o).name().to_owned());
        let visible = self
            .tree
            .workspace_of(con)
            .map_or_else(|| self.tree.is_window_visible(con), |ws| self.tree.is_visible_workspace(ws));
        if hold_commits
            && visible
            && !waits_for_sync(&x11)
            && let Some(hold) = self.x11_hold_deadline(std::time::Instant::now(), output.as_deref())
        {
            self.hold_x11_commits(id, hold, None);
        }
        if rect.width > 0 && rect.height > 0 {
            let geometry = Rectangle::new((rect.x, rect.y).into(), (rect.width, rect.height).into());
            if latest_configure(&x11) != geometry {
                let _ = x11.configure(geometry);
            }
        }
        if let Err(err) = x11.set_mapped(true) {
            tracing::warn!(?err, window = x11.window_id(), "could not map X11 window");
            if let Some(window) = self.windows.get(id).cloned() {
                self.unmanage(&window);
            }
            return false;
        }
        true
    }

    /// Shows a menu, tooltip or other override-redirect window.
    fn map_unmanaged(&mut self, surface: X11Surface) {
        if self.windows.unmanaged.iter().any(|w| w.x11_surface() == Some(&surface)) {
            return;
        }
        let window = Window::new_x11_window(surface.clone());
        // Above every managed window, also for pointer input.
        window.override_z_index(RenderZindex::Overlay as u8);
        self.space.map_element(window.clone(), surface.last_configure().loc, false);
        self.windows.unmanaged.push(window);
        self.surface_gen += 1;
        self.needs_redraw = true;
    }

    /// An X11 window was unmapped or destroyed: drop it from the tree or the unmanaged windows.
    fn forget_x11(&mut self, surface: &X11Surface) {
        if let Some(pos) = self.windows.unmanaged.iter().position(|w| w.x11_surface() == Some(surface)) {
            let window = self.windows.unmanaged.remove(pos);
            self.space.unmap_elem(&window);
            self.surface_gen += 1;
            self.needs_redraw = true;
        }
        if let Some(window) = self.windows.find_x11(surface) {
            self.unmanage(&window);
        }
        self.agent_x11_closed(surface);
        self.x11_keymap_gone(surface);
    }

    /// i3's `handle_configure_request`: windows that are not managed yet and floating windows get what they
    /// ask for; tiled and fullscreen windows keep the tree's geometry (smithay answers with a synthetic
    /// configure after this).
    pub(crate) fn x11_configure_request(
        &mut self,
        surface: &X11Surface,
        (x, y): (Option<i32>, Option<i32>),
        (w, h): (Option<u32>, Option<u32>),
    ) {
        let Some(con) = self.x11_con(surface) else {
            if !surface.is_override_redirect() {
                let mut geometry = surface.last_configure();
                geometry.loc.x = x.unwrap_or(geometry.loc.x);
                geometry.loc.y = y.unwrap_or(geometry.loc.y);
                geometry.size.w = w.map_or(geometry.size.w, |w| w as i32);
                geometry.size.h = h.map_or(geometry.size.h, |h| h as i32);
                let _ = surface.configure(geometry);
            }
            return;
        };
        if self.tree.is_dock(con) {
            if self.tree.reconfigure_dock(con, x, y, h.map(|h| h as i32)) {
                self.apply_layout();
            }
            return;
        }
        let tree = &self.tree;
        let Some(fc) = tree.floating_con_of(con) else { return };
        if tree.workspace_of(con).and_then(|ws| tree.fullscreen_covering(ws)) == Some(con) {
            return;
        }
        // The window's rectangle sits inside the floating container's, which also holds borders and title.
        let c = tree.get(con);
        let (wr, f) = (c.window_rect, tree.get(fc).rect);
        let win = Rect::new(c.rect.x + wr.x, c.rect.y + wr.y, wr.width, wr.height);
        let mut commands = Vec::new();
        let (nx, ny) = (x.map_or(f.x, |x| x - (win.x - f.x)), y.map_or(f.y, |y| y - (win.y - f.y)));
        if (nx, ny) != (f.x, f.y) {
            commands.push(format!("move absolute position {nx} px {ny} px"));
        }
        let nw = w.map_or(f.width, |w| w as i32 + (f.width - win.width));
        let nh = h.map_or(f.height, |h| h as i32 + (f.height - win.height));
        if (nw, nh) != (f.width, f.height) && nw > 0 && nh > 0 {
            commands.push(format!("resize set {nw} px {nh} px"));
        }
        if !commands.is_empty() {
            self.run_on_con(con, &commands.join(", "));
        }
    }

    /// A property of a managed window changed: update the tree (title events, urgency, `for_window` rules
    /// after class or type changes).
    fn x11_property_changed(&mut self, surface: &X11Surface, property: WmWindowProperty) {
        let Some(con) = self.x11_con(surface) else { return };
        let (role, strut, icon) = self
            .xwayland
            .conn
            .as_ref()
            .map(|c| (Some(c.wm_window_role), Some(c.net_wm_strut_partial), Some(c.net_wm_icon)))
            .unwrap_or((None, None, None));
        match property {
            WmWindowProperty::Title => {
                let mut title = non_empty(surface.title());
                if let Some(id) = self.tree.get(con).window.as_ref().and_then(|w| w.id) {
                    title = self.title_for_tree(id, title);
                }
                self.tree.update_window(con, |w| w.title = title);
                self.tree.remanage_window(con);
            }
            WmWindowProperty::Class => {
                let (class, instance) = (non_empty(surface.class()), non_empty(surface.instance()));
                self.tree.update_window(con, |w| (w.class, w.instance) = (class, instance));
                self.tree.remanage_window(con);
            }
            WmWindowProperty::WindowType => {
                let window_type = Some(window_type_name(surface.window_type()).to_string());
                self.tree.update_window(con, |w| w.window_type = window_type);
                self.tree.remanage_window(con);
            }
            WmWindowProperty::Hints => {
                let urgent = is_urgent(surface);
                // It can also be urgent because it opened on a hidden workspace (where `window.urgent` is still false).
                self.tree.set_urgent(con, urgent);
                self.tree.update_window(con, |w| w.urgent = urgent);
                self.tree.remanage_window(con);
            }
            WmWindowProperty::NormalHints => {
                let (min, max) = (size(surface.min_size()), size(surface.max_size()));
                self.tree.update_window(con, |w| (w.min_size, w.max_size) = (min, max));
            }
            WmWindowProperty::TransientFor => {
                let parent = self.x11_transient_for(surface);
                self.tree.update_window(con, |w| w.transient_for = parent);
            }
            WmWindowProperty::Pid => {
                let pid = surface.pid();
                self.tree.update_window(con, |w| w.pid = pid);
            }
            WmWindowProperty::Other(atom) if Some(atom) == role => {
                let role = self.x11_text(surface, |c| c.wm_window_role);
                self.tree.update_window(con, |w| w.window_role = role);
                self.tree.remanage_window(con);
            }
            WmWindowProperty::Other(atom) if atom == u32::from(AtomEnum::WM_CLIENT_MACHINE) => {
                let machine = self.x11_text(surface, |_| atom);
                self.tree.update_window(con, |w| w.machine = machine);
                self.tree.remanage_window(con);
            }
            WmWindowProperty::Other(atom) if Some(atom) == strut => {
                if !self.tree.is_dock(con) {
                    return;
                }
                let Some(reserved) = self.xwayland.conn.as_ref().map(|c| c.strut_partial(surface.window_id())) else {
                    return;
                };
                if !self.tree.update_dock_strut(con, reserved) {
                    return;
                }
            }
            WmWindowProperty::Other(atom) if Some(atom) == icon => {
                if let Some(id) = self.tree.get(con).window.as_ref().and_then(|w| w.id) {
                    self.icons.invalidate_window(id);
                    let layout = self.layouts.current();
                    let shown = layout.outputs.iter().any(|o| {
                        o.items.iter().any(|item| {
                            matches!(item, ri3_tree::snapshot::Item::Title(t) if t.con == con && t.icon.is_some())
                        })
                    });
                    if shown {
                        self.needs_redraw = true;
                    }
                }
                return;
            }
            _ => return,
        }
        self.apply_layout();
    }

    fn x11_fullscreen_request(&mut self, surface: &X11Surface, enable: bool) {
        match self.x11_con(surface) {
            Some(con) if self.tree.is_dock(con) => {}
            Some(con) => self.fullscreen_request(con, enable, None),
            // Not managed yet: it goes fullscreen when it is mapped.
            None => {
                let _ = surface.set_fullscreen(enable);
            }
        }
    }

    fn x11_attention(&mut self, surface: &X11Surface, demands: bool) {
        let _ = surface.set_demands_attention(demands);
        if let Some(con) = self.x11_con(surface) {
            let urgent = is_urgent(surface);
            self.tree.update_window(con, |w| w.urgent = urgent);
            self.apply_layout();
        }
    }

    /// `_NET_ACTIVE_WINDOW`, handled per `focus_on_window_activation` like i3.
    fn x11_activation_request(&mut self, surface: &X11Surface) {
        if let Some(con) = self.x11_con(surface) {
            self.x11_activation(con, false);
        }
    }

    /// `kill` for X11 windows: `WM_DELETE_WINDOW` if the window supports it (smithay destroys it otherwise);
    /// `kill client` disconnects the client like i3's `xcb_kill_client`.
    pub fn kill_x11(&self, surface: &X11Surface, mode: KillMode) {
        match (mode, &self.xwayland.conn) {
            (KillMode::Client, Some(conn)) => conn.kill_client(surface.window_id()),
            _ => {
                if let Err(err) = surface.close() {
                    tracing::warn!(?err, window = surface.window_id(), "could not close X11 window");
                }
            }
        }
    }

    /// Keeps X11's stacking order in line with focus (some X11 apps rely on it, e.g. for transient windows).
    pub fn raise_x11(&mut self, surface: &X11Surface) {
        if let Some(wm) = self.xwayland.wm.as_mut() {
            let _ = wm.raise_window(surface);
        }
    }

    /// Xwayland died: its windows are gone, and new children no longer get a `DISPLAY`.
    fn xwayland_gone(&mut self) {
        tracing::warn!("lost the connection to Xwayland; X11 apps will not run");
        self.xwayland.wm = None;
        // With ri3-session the next X11 app starts another.
        self.xwayland.display = self.keeper.as_ref().and_then(|k| k.x11_display);
        self.xwayland.conn = None;
        self.icons.set_x11_display(None);
        for window in std::mem::take(&mut self.windows.unmanaged) {
            self.space.unmap_elem(&window);
        }
        self.surface_gen += 1;
        let x11: Vec<Window> = self.windows.all().filter(|w| w.is_x11()).cloned().collect();
        for window in x11 {
            self.unmanage(&window);
        }
        self.agent_xwayland_gone();
    }

    // ----- selections between X11 and Wayland -----

    /// A Wayland client set a selection: offer it to X11 clients.
    pub fn x11_offer_selection(&mut self, target: SelectionTarget, mime_types: Option<Vec<String>>) {
        if let Some(wm) = self.xwayland.wm.as_mut()
            && let Err(err) = wm.new_selection(target, mime_types)
        {
            tracing::warn!(?err, ?target, "could not offer the selection to X11 clients");
        }
    }

    /// A Wayland client reads a selection an X11 client owns.
    pub fn x11_send_selection(&mut self, target: SelectionTarget, mime_type: String, fd: OwnedFd) {
        if let Some(wm) = self.xwayland.wm.as_mut()
            && let Err(err) = wm.send_selection(target, mime_type, fd)
        {
            tracing::warn!(?err, ?target, "could not read the X11 selection");
        }
    }
}

impl XWaylandShellHandler for Ri3 {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland.shell_state
    }

    /// Xwayland gives an X11 window its surface with a commit of its own, before the first buffer.
    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        if !surface.is_override_redirect() {
            mark_managed_x11(&wl_surface);
            self.windows.register_x11_surface(&surface, &wl_surface);
        }
        add_pre_commit_hook::<Ri3, _>(&wl_surface, |state, _, surface| state.before_x11_commit(surface));
    }
}

impl XwmHandler for Ri3 {
    /// smithay asks for it at each X11 event, after it may have waited for Xwayland already (see `crate::stall`).
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        crate::stall::begin("X11 events");
        self.xwayland.wm.as_mut().expect("X11 event without a window manager")
    }

    fn new_window(&mut self, _xwm: XwmId, _surface: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _surface: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        self.manage_x11(surface);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, surface: X11Surface) {
        self.map_unmanaged(surface);
    }

    /// Smithay has already withdrawn the window on the X11 side (unparented it, `WM_STATE` withdrawn).
    fn unmapped_window(&mut self, _xwm: XwmId, surface: X11Surface) {
        // Like i3, which puts a withdrawn window back where its frame was (i3/src/tree.c:231): when the app maps it
        // again (GTK shows a hidden dialog again), it asks for that place, not one moved by the border and titlebar.
        if let Some(con) = self.x11_con(&surface).filter(|_| !surface.is_override_redirect()) {
            let frame = self.tree.get(con).rect;
            let mut geometry = surface.last_configure();
            geometry.loc = (frame.x, frame.y).into();
            let _ = surface.configure(geometry);
        }
        self.forget_x11(&surface);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, surface: X11Surface) {
        self.forget_x11(&surface);
    }

    /// The window confirmed an agent's input (`crate::agent::ack`).
    /// Or that it looked up keys typed with a keymap that waits for that (`crate::x11_keymap`).
    fn ping_acked(&mut self, _xwm: XwmId, surface: X11Surface, timestamp: u32) {
        self.x11_keymap_answer(&surface, timestamp);
        self.agent_x11_pong(&surface);
    }

    fn sync_request_timeout(&mut self, _xwm: XwmId, surface: X11Surface) {
        tracing::debug!(window = surface.window_id(), "X11 window late with a new size: not waited for until it answers");
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        surface: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        self.x11_configure_request(&surface, (x, y), (w, h));
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        surface: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        // A window's geometry, which is where its surface is.
        self.surface_gen += 1;
        if self.holds_x11_commits()
            && let Some(id) = self.windows.find_x11(&surface).as_ref().and_then(Windows::id_of)
        {
            self.x11_window_configured(id, geometry.size);
        }
        if let Some(window) = self.windows.unmanaged.iter().find(|w| w.x11_surface() == Some(&surface)).cloned() {
            self.space.relocate_element(&window, geometry.loc);
            self.needs_redraw = true;
        }
    }

    fn property_notify(&mut self, _xwm: XwmId, surface: X11Surface, property: WmWindowProperty) {
        self.x11_property_changed(&surface, property);
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        self.x11_fullscreen_request(&surface, true);
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        self.x11_fullscreen_request(&surface, false);
    }

    fn demands_attention_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        self.x11_attention(&surface, true);
    }

    fn undemands_attention_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        self.x11_attention(&surface, false);
    }

    /// ri3's own connection hears these too, with where they come from (see [`crate::ewmh`]).
    fn active_window_request(&mut self, _xwm: XwmId, surface: X11Surface, _time: u32, _current: Option<X11Surface>) {
        if self.xwayland.conn.as_ref().is_none_or(|x| x.ewmh.is_none()) {
            self.x11_activation_request(&surface);
        }
    }

    fn resize_request(&mut self, _xwm: XwmId, surface: X11Surface, _button: u32, edge: ResizeEdge) {
        self.x11_drag_request(&surface, Some(edge));
    }

    fn move_request(&mut self, _xwm: XwmId, surface: X11Surface, _button: u32) {
        self.x11_drag_request(&surface, None);
    }

    fn stick_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if let Some(con) = self.x11_con(&surface).filter(|&c| !self.tree.is_dock(c)) {
            self.run_on_con(con, "sticky enable");
        }
    }

    fn unstick_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if let Some(con) = self.x11_con(&surface).filter(|&c| !self.tree.is_dock(c)) {
            self.run_on_con(con, "sticky disable");
        }
    }

    fn space_assignment_request(&mut self, _xwm: XwmId, surface: X11Surface, assignment: SpaceAssignment) {
        self.x11_desktop_request(&surface, assignment);
    }

    fn minimize_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        self.x11_iconify_request(&surface);
    }

    /// Like i3, only a window that is modal when it opens floats because of it. The state is kept for the client.
    fn modal_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        let _ = surface.set_modal(true);
    }

    fn unmodal_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        let _ = surface.set_modal(false);
    }

    /// X11 clients may read the Wayland selection while one of them has keyboard focus.
    fn allow_selection_access(&mut self, xwm: XwmId, _selection: SelectionTarget) -> bool {
        matches!(&self.windows.keyboard_focus, Some(KeyboardFocusTarget::X11(s)) if s.xwm_id() == Some(xwm))
    }

    fn send_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        let result = match selection {
            SelectionTarget::Clipboard => {
                request_data_device_client_selection(&self.seat, mime_type, fd).map_err(|e| e.to_string())
            }
            SelectionTarget::Primary => {
                request_primary_client_selection(&self.seat, mime_type, fd).map_err(|e| e.to_string())
            }
        };
        if let Err(err) = result {
            tracing::warn!(?err, ?selection, "could not pass the Wayland selection to X11");
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        match selection {
            SelectionTarget::Clipboard => set_data_device_selection(&self.display_handle, &self.seat, mime_types, ()),
            SelectionTarget::Primary if self.config.config.primary_selection => {
                set_primary_selection(&self.display_handle, &self.seat, mime_types, ());
            }
            SelectionTarget::Primary => {}
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(&self.seat).is_some() {
                    clear_data_device_selection(&self.display_handle, &self.seat);
                }
            }
            SelectionTarget::Primary => {
                if current_primary_selection_userdata(&self.seat).is_some() {
                    clear_primary_selection(&self.display_handle, &self.seat);
                }
            }
        }
    }

    fn disconnected(&mut self, _xwm: XwmId) {
        self.xwayland_gone();
    }
}
