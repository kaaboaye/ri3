//! ri3 running as a window of another Wayland compositor (normally the user's ri3), drawn on the CPU and
//! presented through `wl_shm`. Agent sessions use this: everything inside (windows, popups, dialogs, the
//! clipboard, keyboard focus) stays inside the session, and the session keeps rendering while hidden.
//!
//! The desktop inside always has the same size, [`DESKTOP`], so for the agent nothing moves when the user rearranges
//! their windows. The parent scales it into the window, with bars beside it where the shape differs. In a window with
//! room for more pixels the desktop is drawn at a higher scale, like on a high resolution monitor, so it stays sharp.

use std::os::fd::{AsFd, OwnedFd};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, Offscreen};
use smithay::desktop::{Space, Window as DesktopWindow};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode as LoopMode, PostAction};
use smithay::reexports::pixman;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Physical, Rectangle, Transform};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{self, WpFractionalScaleV1};
use smithay_client_toolkit::reexports::protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::wp_viewport::WpViewport;
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keymap, Keysym, Modifiers, RawModifiers};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::subcompositor::SubcompositorState;
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_buffer, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_subsurface, wl_surface};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle};

use super::CLEAR_COLOR;
use super::nested_frames::{Frames, Picture};
use crate::agent::DESKTOP;
use crate::agent::control::UserInput;
use crate::render::Scene;
use crate::state::Ri3;

/// The desktop is drawn at multiples of 1/40, where its size is a whole number of pixels, and at most at this scale.
const SCALE_STEPS: i32 = 40;
const MAX_SCALE: i32 = 4;

/// Something the parent compositor told us, handled with access to the whole state.
#[derive(Debug)]
pub enum NestedEvent {
    /// The window's size, or the scale of the monitor it is on, changed.
    Resize,
    Close,
    /// The connection is gone.
    Lost,
    Keymap(String),
    Input(UserInput),
}

/// Where the desktop is in the window, in the parent's logical pixels, and the scale it is drawn at.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fit {
    position: (i32, i32),
    size: (i32, i32),
    /// In steps of 1/[`SCALE_STEPS`].
    scale: i32,
}

/// Fits the desktop into a window: pixel by pixel as large as it gets, or scaled down if it has more pixels than the
/// window.
fn fit(window: (i32, i32), monitor_scale: f64) -> Fit {
    let (w, h) = (f64::from(DESKTOP.0), f64::from(DESKTOP.1));
    let shrink = (f64::from(window.0) / w).min(f64::from(window.1) / h);
    let steps = f64::from(SCALE_STEPS);
    // A hair more, as the division may have lost it.
    let scale = (shrink * monitor_scale * steps + 1e-6).floor().clamp(steps, f64::from(MAX_SCALE) * steps);
    let shown = shrink.min(scale / steps / monitor_scale);
    let size = ((w * shown).round().max(1.0) as i32, (h * shown).round().max(1.0) as i32);
    Fit { position: ((window.0 - size.0) / 2, (window.1 - size.1) / 2), size, scale: scale as i32 }
}

impl Fit {
    /// A place in the window on the desktop. `None` on the bars.
    fn to_desktop(self, (x, y): (f64, f64)) -> Option<(f64, f64)> {
        let map = |at: f64, position: i32, size: i32, desktop: i32| {
            let inside = (at - f64::from(position)) / f64::from(size);
            (0.0..1.0).contains(&inside).then(|| inside * f64::from(desktop))
        };
        Some((map(x, self.position.0, self.size.0, DESKTOP.0)?, map(y, self.position.1, self.size.1, DESKTOP.1)?))
    }

    fn mode(self) -> Mode {
        Mode { size: (DESKTOP.0 * self.scale / SCALE_STEPS, DESKTOP.1 * self.scale / SCALE_STEPS).into(), refresh: 60_000 }
    }

    fn output_scale(self) -> Scale {
        Scale::Fractional(f64::from(self.scale) / f64::from(SCALE_STEPS))
    }
}

struct Client {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    /// All black; the desktop is in a surface on top, which takes no input.
    window: Window,
    window_view: WpViewport,
    black: wl_buffer::WlBuffer,
    desktop: wl_surface::WlSurface,
    desktop_place: wl_subsurface::WlSubsurface,
    desktop_view: WpViewport,
    size: (i32, i32),
    monitor_scale: f64,
    fit: Fit,
    pool: SlotPool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    configured: bool,
    /// The parent asked for the next frame.
    frame_wanted: bool,
    events: Vec<NestedEvent>,
}

pub struct Nested {
    pub renderer: PixmanRenderer,
    output: Output,
    buffer: pixman::Image<'static, 'static>,
    damage_tracker: OutputDamageTracker,
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    frames: Frames,
    /// The render buffer holds a complete previous frame.
    rendered_once: bool,
    /// The window is closed, or the parent is gone. Everything else goes on until the session ends.
    hidden: bool,
}

/// For Wayland objects without events that matter, and the scale of the monitor.
struct Extra;

impl<I: Proxy> Dispatch2<I, Client> for Extra {
    fn event(&self, _: &mut Client, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<Client>) {}
}

struct MonitorScale;

impl Dispatch2<WpFractionalScaleV1, Client> for MonitorScale {
    fn event(
        &self,
        client: &mut Client,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<Client>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            client.monitor_scale = f64::from(scale) / 120.0;
            client.events.push(NestedEvent::Resize);
        }
    }
}

impl Nested {
    pub fn new(
        dh: &DisplayHandle,
        loop_handle: &LoopHandle<'static, Ri3>,
        space: &mut Space<DesktopWindow>,
        title: &str,
    ) -> Result<Nested, Box<dyn std::error::Error>> {
        let conn = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init::<Client>(&conn)?;
        let qh = queue.handle();
        let compositor = CompositorState::bind(&globals, &qh)?;
        let xdg_shell = XdgShell::bind(&globals, &qh)?;
        let shm = Shm::bind(&globals, &qh)?;
        let surface = compositor.create_surface(&qh);
        let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
        window.set_title(title);
        window.set_app_id("ri3-agent");
        let viewporter: WpViewporter = globals.bind(&qh, 1..=1, Extra)?;
        let subcompositor = SubcompositorState::bind(compositor.wl_compositor().clone(), &globals, &qh)?;
        let (desktop_place, desktop) = subcompositor.create_subsurface(window.wl_surface().clone(), &qh);
        desktop_place.set_desync();
        desktop.set_input_region(Some(Region::new(&compositor)?.wl_region()));
        if let Ok(manager) = globals.bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, Extra) {
            manager.get_fractional_scale(window.wl_surface(), &qh, MonitorScale);
        }
        window.commit();
        let fit = fit(DESKTOP, 1.0);
        let (w, h) = DESKTOP;
        let pool = SlotPool::new((w * h * 4) as usize, &shm)?;
        let pixels: WpSinglePixelBufferManagerV1 = globals.bind(&qh, 1..=1, Extra)?;
        let black = pixels.create_u32_rgba_buffer(0, 0, 0, u32::MAX, &qh, Extra);
        let client = Client {
            registry_state: RegistryState::new(&globals),
            seat_state: SeatState::new(&globals, &qh),
            output_state: OutputState::new(&globals, &qh),
            shm,
            window_view: viewporter.get_viewport(window.wl_surface(), &qh, Extra),
            desktop_view: viewporter.get_viewport(&desktop, &qh, Extra),
            window,
            black,
            desktop,
            desktop_place,
            size: DESKTOP,
            monitor_scale: 1.0,
            fit,
            pool,
            keyboard: None,
            pointer: None,
            configured: false,
            frame_wanted: false,
            events: Vec::new(),
        };

        let output = Output::new(
            "AGENT-1".to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "ri3".into(),
                model: "agent session".into(),
                serial_number: String::new(),
            },
        );
        let mode = fit.mode();
        output.change_current_state(Some(mode), Some(Transform::Normal), Some(fit.output_scale()), Some((0, 0).into()));
        output.set_preferred(mode);
        output.create_global::<Ri3>(dh);
        space.map_output(&output, (0, 0));

        let mut renderer = PixmanRenderer::new()?;
        let buffer = renderer.create_buffer(Fourcc::Argb8888, (w, h).into())?;
        let damage_tracker = OutputDamageTracker::from_output(&output);

        let fd: OwnedFd = conn.as_fd().try_clone_to_owned()?;
        loop_handle.insert_source(Generic::new(fd, Interest::READ, LoopMode::Level), |_, _, state| {
            Ok(if state.dispatch_nested() { PostAction::Continue } else { PostAction::Remove })
        })?;

        // The window and its first commit are still buffered: send them, or the parent never sees us.
        conn.flush()?;
        Ok(Nested {
            renderer,
            output,
            buffer,
            damage_tracker,
            conn,
            queue,
            client,
            frames: Frames::default(),
            rendered_once: false,
            hidden: false,
        })
    }

    pub fn set_title(&self, title: &str) {
        self.client.window.set_title(title);
        self.flush();
    }

    /// Closes the window while the session goes on.
    pub fn hide(&mut self) {
        if !std::mem::replace(&mut self.hidden, true) {
            self.client.window.attach(None, 0, 0);
            self.client.window.commit();
            self.flush();
        }
    }

    pub fn output(&self) -> &Output {
        &self.output
    }

    /// Already-rendered pixel buffer, once at least one frame has been drawn.
    pub fn framebuffer(&self) -> Option<&pixman::Image<'static, 'static>> {
        self.rendered_once.then_some(&self.buffer)
    }

    /// Sends buffered requests to the parent.
    pub fn flush(&self) {
        let _ = self.conn.flush();
    }

    /// Reads and handles the parent's events; returns them for the compositor to act on.
    fn dispatch(&mut self) -> Vec<NestedEvent> {
        if let Some(guard) = self.conn.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => {
                    tracing::warn!(?err, "lost the parent compositor");
                    return vec![NestedEvent::Lost];
                }
            }
        }
        if let Err(err) = self.queue.dispatch_pending(&mut self.client) {
            tracing::warn!(?err, "lost the parent compositor");
            return vec![NestedEvent::Lost];
        }
        if std::mem::take(&mut self.client.frame_wanted) {
            self.frames.wanted();
        }
        // The parent may be ready for what was drawn meanwhile.
        self.present();
        let _ = self.conn.flush();
        std::mem::take(&mut self.client.events)
    }

    /// Fits the desktop into the window as it is now. Returns whether it has to be drawn at another scale.
    fn resize(&mut self) -> bool {
        if self.hidden {
            return false;
        }
        let client = &mut self.client;
        let before = std::mem::replace(&mut client.fit, fit(client.size, client.monitor_scale));
        let Fit { position, size, scale } = client.fit;
        client.desktop_place.set_position(position.0, position.1);
        client.desktop_view.set_destination(size.0, size.1);
        client.desktop.commit();
        client.window_view.set_destination(client.size.0, client.size.1);
        if client.configured {
            let surface = client.window.wl_surface();
            surface.attach(Some(&client.black), 0, 0);
            surface.damage_buffer(0, 0, 1, 1);
            surface.commit();
        }
        if scale == before.scale {
            return false;
        }
        let mode = client.fit.mode();
        self.output.change_current_state(Some(mode), None, Some(client.fit.output_scale()), None);
        self.output.set_preferred(mode);
        if let Ok(buffer) = self.renderer.create_buffer(Fourcc::Argb8888, (mode.size.w, mode.size.h).into()) {
            self.buffer = buffer;
            self.rendered_once = false;
        }
        self.damage_tracker = OutputDamageTracker::from_output(&self.output);
        true
    }

    /// Draws the output. Returns the damaged physical rectangles (empty if nothing changed).
    pub fn render(&mut self, scene: &mut Scene) -> Vec<Rectangle<i32, Physical>> {
        let elements = scene.output_elements(&mut self.renderer, &self.output);
        let Ok(mut framebuffer) = self.renderer.bind(&mut self.buffer) else { return Vec::new() };
        let mut damaged = Vec::new();
        // The buffer keeps the previous frame (until a resize replaces it).
        let age = if self.rendered_once { 1 } else { 0 };
        match self.damage_tracker.render_output(&mut self.renderer, &mut framebuffer, age, &elements, CLEAR_COLOR) {
            Ok(result) => {
                self.rendered_once = true;
                if let Some(damage) = result.damage {
                    self.frames.damage(damage);
                    damaged = damage.to_vec();
                }
            }
            Err(err) => tracing::warn!(?err, "render failed"),
        }
        drop(framebuffer);
        self.present();
        damaged
    }

    /// Shows what has been drawn in the parent's window, if it is ready for a frame.
    fn present(&mut self) {
        if !self.client.configured || !self.rendered_once || self.hidden {
            return;
        }
        let (size, stride) = ((self.buffer.width() as i32, self.buffer.height() as i32), self.buffer.stride());
        // Safety: the image owns that many bytes, and nothing draws into it meanwhile.
        let pixels =
            unsafe { std::slice::from_raw_parts(self.buffer.data() as *const u8, stride * self.buffer.height()) };
        let Client { pool, desktop, .. } = &mut self.client;
        self.frames.present(&Picture { pixels, stride, size }, pool, desktop, &self.queue.handle());
        let _ = self.conn.flush();
    }
}

impl Ri3 {
    /// Handles everything the parent compositor sent. Returns whether there will be more.
    fn dispatch_nested(&mut self) -> bool {
        let crate::backend::Backend::Nested(nested) = &mut self.backend else { return false };
        let mut connected = true;
        for event in nested.dispatch() {
            connected &= !matches!(event, NestedEvent::Lost);
            self.handle_nested_event(event);
        }
        connected
    }

    fn handle_nested_event(&mut self, event: NestedEvent) {
        match event {
            NestedEvent::Resize => {
                if let crate::backend::Backend::Nested(nested) = &mut self.backend
                    && nested.resize()
                {
                    self.output_gen += 1;
                    self.surface_gen += 1;
                    self.apply_layout();
                    self.needs_redraw = true;
                }
            }
            NestedEvent::Close => self.end_session(),
            NestedEvent::Lost => {
                if let crate::backend::Backend::Nested(nested) = &mut self.backend {
                    nested.hidden = true;
                }
                self.user_input(UserInput::Focus(false));
                self.end_session();
            }
            NestedEvent::Keymap(keymap) => {
                let keyboard = self.seat.get_keyboard().unwrap();
                if let Err(err) = keyboard.set_keymap_from_string(self, keymap) {
                    tracing::warn!(?err, "could not use the parent's keymap");
                }
            }
            NestedEvent::Input(input) => self.user_input(input),
        }
    }
}

impl CompositorHandler for Client {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_wanted = true;
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Client {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for Client {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.events.push(NestedEvent::Close);
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, configure: WindowConfigure, _: u32) {
        let w = configure.new_size.0.map(|v| v.get() as i32).unwrap_or(DESKTOP.0);
        let h = configure.new_size.1.map(|v| v.get() as i32).unwrap_or(DESKTOP.1);
        self.configured = true;
        self.size = (w, h);
        self.events.push(NestedEvent::Resize);
    }
}

impl SeatHandler for Client {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard
            && let Some(k) = self.keyboard.take()
        {
            k.release();
        }
        if capability == Capability::Pointer
            && let Some(p) = self.pointer.take()
        {
            p.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for Client {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.input(UserInput::Focus(true));
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.input(UserInput::Focus(false));
    }

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key(event, true);
    }

    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key(event, false);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        // The session's own xkb state derives modifiers from the forwarded keys, but NumLock and CapsLock may have
        // been turned on elsewhere.
        self.input(UserInput::Locks { num: modifiers.num_lock, caps: modifiers.caps_lock });
    }

    fn update_keymap(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, keymap: Keymap<'_>) {
        self.events.push(NestedEvent::Keymap(keymap.as_string()));
    }
}

impl PointerHandler for Client {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.input(UserInput::Pointer(self.fit.to_desktop(event.position)));
                }
                PointerEventKind::Press { button, .. } => self.input(UserInput::Button { button, pressed: true }),
                PointerEventKind::Release { button, .. } => self.input(UserInput::Button { button, pressed: false }),
                PointerEventKind::Axis { horizontal, vertical, .. } => {
                    self.input(UserInput::Scroll { horizontal: horizontal.absolute, vertical: vertical.absolute })
                }
                PointerEventKind::Leave { .. } => self.input(UserInput::Pointer(None)),
            }
        }
    }
}

impl Client {
    fn input(&mut self, input: UserInput) {
        self.events.push(NestedEvent::Input(input));
    }

    fn key(&mut self, event: KeyEvent, pressed: bool) {
        // Wayland sends evdev codes; xkb keycodes are offset by 8.
        self.input(UserInput::Key { keycode: event.raw_code + 8, pressed, modifier: event.keysym.is_modifier_key() });
    }
}

impl ShmHandler for Client {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Client {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(Client);
smithay_client_toolkit::delegate_dispatch2!(Client);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_fits_into_any_window() {
        // Pixel by pixel in the middle.
        assert_eq!(fit((1300, 900), 1.0), Fit { position: (10, 50), size: (1280, 800), scale: 40 });
        // Larger and sharp.
        assert_eq!(fit((2560, 1440), 1.0), Fit { position: (128, 0), size: (2304, 1440), scale: 72 });
        // On a monitor with twice the pixels a window half the size has room for all of them.
        assert_eq!(fit((640, 400), 2.0), Fit { position: (0, 0), size: (640, 400), scale: 40 });
        // Scaled down, never distorted.
        assert_eq!(fit((640, 1000), 1.0), Fit { position: (0, 300), size: (640, 400), scale: 40 });
        assert!(fit((1, 1), 1.0).size.0 >= 1);
    }

    #[test]
    fn clicks_land_where_the_desktop_shows_them() {
        let half = fit((640, 1000), 1.0);
        assert_eq!(half.to_desktop((320.0, 500.0)), Some((640.0, 400.0)));
        assert_eq!(half.to_desktop((0.0, 300.0)), Some((0.0, 0.0)));
        assert_eq!(half.to_desktop((320.0, 299.0)), None);
        assert_eq!(half.to_desktop((320.0, 700.0)), None);
    }
}
