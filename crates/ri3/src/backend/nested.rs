//! ri3 running as a window of another Wayland compositor (normally the user's ri3), drawn on the CPU and
//! presented through `wl_shm`. Agent sessions use this: everything inside (windows, popups, dialogs, the
//! clipboard, keyboard focus) stays inside the session, and the session keeps rendering while hidden.

use std::os::fd::{AsFd, OwnedFd};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, Offscreen};
use smithay::desktop::{Space, Window as DesktopWindow};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode as LoopMode, PostAction};
use smithay::reexports::pixman;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::Transform;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keymap, Keysym, Modifiers, RawModifiers};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, EventQueue, QueueHandle};

use super::CLEAR_COLOR;
use crate::render::Scene;
use crate::state::Ri3;

/// Size used until the parent compositor picks one (e.g. while the session's workspace is hidden).
pub const DEFAULT_SIZE: (i32, i32) = (1280, 720);

/// Something the parent compositor told us, handled with access to the whole state.
#[derive(Debug)]
pub enum NestedEvent {
    Resize(i32, i32),
    Close,
    Keymap(String),
    Key { keycode: u32, pressed: bool },
    KeyboardFocus(bool),
    PointerMotion(f64, f64),
    PointerButton { button: u32, pressed: bool },
    PointerAxis { horizontal: f64, vertical: f64 },
}

struct Client {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    window: Window,
    pool: SlotPool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    configured: bool,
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
    /// Whether the last frame changed anything that the parent has not seen yet.
    dirty: bool,
    /// The render buffer holds a complete previous frame.
    rendered_once: bool,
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
        window.commit();
        let (w, h) = DEFAULT_SIZE;
        let pool = SlotPool::new((w * h * 4) as usize, &shm)?;
        let client = Client {
            registry_state: RegistryState::new(&globals),
            seat_state: SeatState::new(&globals, &qh),
            output_state: OutputState::new(&globals, &qh),
            shm,
            window,
            pool,
            keyboard: None,
            pointer: None,
            configured: false,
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
        let mode = Mode { size: (w, h).into(), refresh: 60_000 };
        output.change_current_state(Some(mode), Some(Transform::Normal), None, Some((0, 0).into()));
        output.set_preferred(mode);
        output.create_global::<Ri3>(dh);
        space.map_output(&output, (0, 0));

        let mut renderer = PixmanRenderer::new()?;
        let buffer = renderer.create_buffer(Fourcc::Argb8888, (w, h).into())?;
        let damage_tracker = OutputDamageTracker::from_output(&output);

        let fd: OwnedFd = conn.as_fd().try_clone_to_owned()?;
        loop_handle.insert_source(Generic::new(fd, Interest::READ, LoopMode::Level), |_, _, state| {
            state.dispatch_nested();
            Ok(PostAction::Continue)
        })?;

        // The window and its first commit are still buffered: send them, or the parent never sees us.
        conn.flush()?;
        Ok(Nested { renderer, output, buffer, damage_tracker, conn, queue, client, dirty: true, rendered_once: false })
    }

    pub fn output(&self) -> &Output {
        &self.output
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
                    tracing::error!(?err, "lost the parent compositor");
                    return vec![NestedEvent::Close];
                }
            }
        }
        if let Err(err) = self.queue.dispatch_pending(&mut self.client) {
            tracing::error!(?err, "lost the parent compositor");
            self.client.events.push(NestedEvent::Close);
        }
        let _ = self.conn.flush();
        std::mem::take(&mut self.client.events)
    }

    fn resize(&mut self, w: i32, h: i32) {
        let mode = Mode { size: (w, h).into(), refresh: 60_000 };
        self.output.change_current_state(Some(mode), None, None, None);
        self.output.set_preferred(mode);
        if let Ok(buffer) = self.renderer.create_buffer(Fourcc::Argb8888, (w, h).into()) {
            self.buffer = buffer;
            self.rendered_once = false;
        }
        self.damage_tracker = OutputDamageTracker::from_output(&self.output);
        self.dirty = true;
    }

    pub fn render(&mut self, scene: &mut Scene) {
        let elements = scene.output_elements(&mut self.renderer, &self.output);
        let Ok(mut framebuffer) = self.renderer.bind(&mut self.buffer) else { return };
        // The buffer keeps the previous frame (until a resize replaces it).
        let age = if self.rendered_once { 1 } else { 0 };
        match self.damage_tracker.render_output(&mut self.renderer, &mut framebuffer, age, &elements, CLEAR_COLOR) {
            Ok(result) => {
                self.rendered_once = true;
                if result.damage.is_some_and(|d| !d.is_empty()) {
                    self.dirty = true;
                }
            }
            Err(err) => tracing::warn!(?err, "render failed"),
        }
        drop(framebuffer);
        if self.dirty && self.client.configured {
            self.present();
        }
    }

    /// Copies the rendered frame into a shm buffer and shows it in the parent's window.
    fn present(&mut self) {
        let (w, h) = (self.buffer.width() as i32, self.buffer.height() as i32);
        let stride = w * 4;
        let Ok((buffer, canvas)) = self.client.pool.create_buffer(w, h, stride, wl_shm::Format::Argb8888) else {
            return;
        };
        let src_stride = self.buffer.stride();
        let src = unsafe {
            std::slice::from_raw_parts(self.buffer.data() as *const u8, src_stride * self.buffer.height())
        };
        for row in 0..h as usize {
            let dst = &mut canvas[row * stride as usize..(row + 1) * stride as usize];
            dst.copy_from_slice(&src[row * src_stride..row * src_stride + stride as usize]);
        }
        let surface = self.client.window.wl_surface();
        if buffer.attach_to(surface).is_ok() {
            surface.damage_buffer(0, 0, w, h);
            surface.commit();
            self.dirty = false;
        }
        let _ = self.conn.flush();
    }
}

impl Ri3 {
    /// Handles everything the parent compositor sent.
    pub fn dispatch_nested(&mut self) {
        let crate::backend::Backend::Nested(nested) = &mut self.backend else { return };
        for event in nested.dispatch() {
            self.handle_nested_event(event);
        }
    }

    fn handle_nested_event(&mut self, event: NestedEvent) {
        use smithay::backend::input::{ButtonState, KeyState};
        use smithay::input::keyboard::FilterResult;
        use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
        use smithay::utils::SERIAL_COUNTER;

        let time = smithay::backend::input::InputTime::now();
        match event {
            NestedEvent::Resize(w, h) => {
                if let crate::backend::Backend::Nested(n) = &mut self.backend {
                    let current = n.output.current_mode().map(|m| (m.size.w, m.size.h));
                    if current != Some((w, h)) {
                        n.resize(w, h);
                        if let Some(o) = self.tree.output_by_name(&n.output.name()) {
                            self.tree.set_output_rect(o, ri3_tree::Rect::new(0, 0, w, h));
                        }
                        self.apply_layout();
                    }
                }
            }
            NestedEvent::Close => self.loop_signal.stop(),
            NestedEvent::Keymap(keymap) => {
                let keyboard = self.seat.get_keyboard().unwrap();
                if let Err(err) = keyboard.set_keymap_from_string(self, keymap) {
                    tracing::warn!(?err, "could not use the parent's keymap");
                }
            }
            NestedEvent::Key { keycode, pressed } => {
                let keyboard = self.seat.get_keyboard().unwrap();
                let state = if pressed { KeyState::Pressed } else { KeyState::Released };
                // Wayland sends evdev codes; xkb keycodes are offset by 8.
                keyboard.input::<(), _>(self, (keycode + 8).into(), state, SERIAL_COUNTER.next_serial(), time, |_, _, _| {
                    FilterResult::Forward
                });
                self.update_bar_modifiers();
            }
            NestedEvent::KeyboardFocus(focused) => self.user_in_control = focused,
            NestedEvent::PointerMotion(x, y) => {
                let location = (x, y).into();
                let under = self.surface_under(location);
                let pointer = self.seat.get_pointer().unwrap();
                pointer.motion(self, under, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
                pointer.frame(self);
            }
            NestedEvent::PointerButton { button, pressed } => {
                let pointer = self.seat.get_pointer().unwrap();
                if pressed && !pointer.is_grabbed() && !self.layer_click(pointer.current_location()) {
                    let target = self.space.element_under(pointer.current_location()).map(|(w, _)| w.clone());
                    if let Some(window) = target {
                        self.focus_window(&window);
                    }
                }
                let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
                pointer.button(self, &ButtonEvent { button, state, serial: SERIAL_COUNTER.next_serial(), time });
                pointer.frame(self);
            }
            NestedEvent::PointerAxis { horizontal, vertical } => {
                let pointer = self.seat.get_pointer().unwrap();
                let mut frame = AxisFrame::new(time);
                if horizontal != 0.0 {
                    frame = frame.value(smithay::backend::input::Axis::Horizontal, horizontal);
                }
                if vertical != 0.0 {
                    frame = frame.value(smithay::backend::input::Axis::Vertical, vertical);
                }
                pointer.axis(self, frame);
                pointer.frame(self);
            }
        }
    }
}

impl CompositorHandler for Client {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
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
        let w = configure.new_size.0.map(|v| v.get() as i32).unwrap_or(DEFAULT_SIZE.0);
        let h = configure.new_size.1.map(|v| v.get() as i32).unwrap_or(DEFAULT_SIZE.1);
        self.configured = true;
        self.events.push(NestedEvent::Resize(w, h));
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
        self.events.push(NestedEvent::KeyboardFocus(true));
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.events.push(NestedEvent::KeyboardFocus(false));
    }

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.events.push(NestedEvent::Key { keycode: event.raw_code, pressed: true });
    }

    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.events.push(NestedEvent::Key { keycode: event.raw_code, pressed: false });
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        // The session's own xkb state derives modifiers from the forwarded keys.
    }

    fn update_keymap(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, keymap: Keymap<'_>) {
        self.events.push(NestedEvent::Keymap(keymap.as_string()));
    }
}

impl PointerHandler for Client {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let (x, y) = event.position;
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.events.push(NestedEvent::PointerMotion(x, y));
                }
                PointerEventKind::Press { button, .. } => self.events.push(NestedEvent::PointerButton { button, pressed: true }),
                PointerEventKind::Release { button, .. } => {
                    self.events.push(NestedEvent::PointerButton { button, pressed: false })
                }
                PointerEventKind::Axis { horizontal, vertical, .. } => self.events.push(NestedEvent::PointerAxis {
                    horizontal: horizontal.absolute,
                    vertical: vertical.absolute,
                }),
                PointerEventKind::Leave { .. } => {}
            }
        }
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
