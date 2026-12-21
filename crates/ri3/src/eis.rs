//! Emulated Input Server (EIS / libei) for the RemoteDesktop and InputCapture portals.
//!
//! Each `ConnectToEIS` portal call pairs a Unix stream socket: the client end goes back over D-Bus as a file
//! descriptor, while the server end lives here on calloop via `reis::calloop::EisRequestSource`.
//!
//! - **RemoteDesktop** sessions are EIS *sender* clients: the client binds a seat, receives virtual devices
//!   (keyboard, pointer, absolute pointer, touchscreen) with the current keymap and output/stream regions, and
//!   injects input events through the compositor's standard input path.
//! - **InputCapture** sessions are EIS *receiver* clients: the client binds a seat and receives virtual keyboard
//!   and pointer devices; when a pointer barrier triggers capture, ri3 calls `start_emulating(activation_id)` and
//!   forwards real input events here until `Release`, `Disable`, `Super+Escape`, or session lock calls
//!   `stop_emulating()`.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use reis::calloop::{EisRequestSource, EisRequestSourceEvent};
use reis::ei::connection::DisconnectReason;
use reis::eis;
use reis::eis::button::ButtonState as EisButtonState;
use reis::eis::device::DeviceType;
use reis::eis::handshake::ContextType;
use reis::eis::keyboard::{KeyState as EisKeyState, KeymapType};
use reis::enumflags2::BitFlags;
use reis::request::{Connection, Device, DeviceCapability, EisRequest, Seat};
use smithay::backend::input::{Axis, AxisSource, InputTime};
use smithay::input::pointer::AxisFrame;
use smithay::reexports::calloop::{EventSource, Poll, PostAction, Readiness, RegistrationToken, Token, TokenFactory};
use smithay::utils::{Clock, Monotonic};

use crate::state::Ri3;

/// Device bitmask values shared by RemoteDesktop (`AvailableDeviceTypes`) and InputCapture (`SupportedCapabilities`).
pub const DEV_KEYBOARD: u32 = 1;
pub const DEV_POINTER: u32 = 2;
pub const DEV_TOUCHSCREEN: u32 = 4;

/// How often one EIS client may bind its seat. Each bind that adds a keyboard sends it a keymap file descriptor, which
/// counts against the user's limit of descriptors in flight until the client reads it; apps bind once or twice.
const MAX_BINDS_PER_CLIENT: u32 = 8;

/// Signed logical rectangle before normalization to unsigned EIS region offsets.
#[derive(Debug, Clone, PartialEq)]
pub struct RawEisRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub mapping_id: Option<String>,
}

/// A logical coordinate region advertised on absolute EIS devices (outputs or screen-cast streams).
#[derive(Debug, Clone, PartialEq)]
pub struct EisRegion {
    pub offset_x: u32,
    pub offset_y: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub mapping_id: Option<String>,
}

/// Shifts signed logical rectangles so all offsets are non-negative for EIS, returning the `(origin_x, origin_y)`
/// to add back to incoming absolute coordinates.
pub fn normalize_regions(raw: &[RawEisRegion]) -> ((i32, i32), Vec<EisRegion>) {
    let min_x = raw.iter().map(|r| r.x).min().unwrap_or(0).min(0);
    let min_y = raw.iter().map(|r| r.y).min().unwrap_or(0).min(0);
    let regions = raw
        .iter()
        .map(|r| EisRegion {
            offset_x: (i64::from(r.x) - i64::from(min_x)).max(0) as u32,
            offset_y: (i64::from(r.y) - i64::from(min_y)).max(0) as u32,
            width: r.width.max(1),
            height: r.height.max(1),
            scale: r.scale,
            mapping_id: r.mapping_id.clone(),
        })
        .collect();
    ((min_x, min_y), regions)
}

/// Which portal owns an EIS connection and what device types were granted to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EisRole {
    Sender { session: String, devices: u32 },
    Receiver { session: String, capabilities: u32 },
}

impl EisRole {
    pub fn session(&self) -> &str {
        match self {
            EisRole::Sender { session, .. } | EisRole::Receiver { session, .. } => session,
        }
    }

    fn expected_context_type(&self) -> ContextType {
        match self {
            EisRole::Sender { .. } => ContextType::Sender,
            EisRole::Receiver { .. } => ContextType::Receiver,
        }
    }

    fn bitmask(&self) -> u32 {
        match self {
            EisRole::Sender { devices, .. } => *devices,
            EisRole::Receiver { capabilities, .. } => *capabilities,
        }
    }
}

#[derive(Default)]
struct PendingScroll {
    dx: f64,
    dy: f64,
    v120_x: i32,
    v120_y: i32,
    stop_x: bool,
    stop_y: bool,
    has_data: bool,
}

struct EisClient {
    id: u64,
    role: EisRole,
    token: Option<RegistrationToken>,
    connection: Option<Connection>,
    seat: Option<Seat>,
    keyboard: Option<Device>,
    pointer: Option<Device>,
    pointer_abs: Option<Device>,
    touch: Option<Device>,
    /// True while a receiver client is receiving captured events (`start_emulating` sent).
    emulating: bool,
    /// Last `start_emulating` sequence number (reused if keyboard device is recreated on layout change).
    last_sequence: u32,
    /// Signed logical origin added back to absolute coordinates from this client (supports negative monitor positions).
    region_origin: (i32, i32),
    /// Evdev keys currently pressed on a receiver client, released on `stop_emulating`.
    receiver_keys: Vec<u32>,
    /// Evdev buttons currently pressed on a receiver client, released on `stop_emulating`.
    receiver_buttons: Vec<u32>,
    /// Scroll events accumulated within one EIS frame on a sender client.
    scroll: PendingScroll,
    /// Pending touch frame on a sender client.
    touch_dirty: bool,
    /// Seat binds so far (see [`MAX_BINDS_PER_CLIENT`]).
    binds: u32,
}

#[derive(Default)]
pub struct EisServer {
    clients: Vec<EisClient>,
    next_id: u64,
}

impl EisServer {
    /// Whether `session` already has an active EIS connection (at most one per session).
    pub fn has_session(&self, session: &str) -> bool {
        self.clients.iter().any(|c| c.role.session() == session)
    }

    /// Bitmask (`DEV_KEYBOARD | DEV_POINTER`) of capabilities for which `session` currently has
    /// a connected EIS receiver with a live, bound virtual device.
    pub fn ready_receiver_capabilities(&self, session: &str) -> u32 {
        let mut mask = 0u32;
        for c in &self.clients {
            if matches!(&c.role, EisRole::Receiver { session: s, .. } if s == session) && c.connection.is_some() {
                if c.keyboard.is_some() {
                    mask |= DEV_KEYBOARD;
                }
                if c.pointer.is_some() {
                    mask |= DEV_POINTER;
                }
            }
        }
        mask
    }

    /// Whether `session` has a connected EIS receiver with at least one bound virtual device ready to receive events.
    pub fn has_ready_receiver(&self, session: &str) -> bool {
        self.ready_receiver_capabilities(session) != 0
    }
}

/// [`EisRequestSource`] with one last `None` event once reis removes it, so that ri3 forgets the client also when reis
/// ends it without an event of its own: after a failed handshake (a bad message, the client closing, or file
/// descriptors from it, which the patched reis in `vendor/reis` refuses in the read that takes the bytes).
struct EisSource(EisRequestSource);

impl EventSource for EisSource {
    type Event = Option<Result<EisRequestSourceEvent, reis::Error>>;
    type Metadata = Option<Connection>;
    type Ret = std::io::Result<PostAction>;
    type Error = std::io::Error;

    fn process_events<F>(&mut self, readiness: Readiness, token: Token, mut cb: F) -> std::io::Result<PostAction>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        let action = self.0.process_events(readiness, token, |event, connection| {
            let mut connection = Some(connection.clone());
            cb(Some(event), &mut connection)
        })?;
        if action == PostAction::Remove {
            cb(None, &mut None)?;
        }
        Ok(action)
    }

    fn register(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> smithay::reexports::calloop::Result<()> {
        self.0.register(poll, token_factory)
    }

    fn reregister(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> smithay::reexports::calloop::Result<()> {
        self.0.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> smithay::reexports::calloop::Result<()> {
        self.0.unregister(poll)
    }
}

fn now_micros() -> u64 {
    let now = Clock::<Monotonic>::new().now();
    std::time::Duration::from(now).as_micros() as u64
}

fn seat_capabilities(role: &EisRole) -> BitFlags<DeviceCapability> {
    let mask = role.bitmask();
    let mut caps = BitFlags::empty();
    if mask & DEV_KEYBOARD != 0 {
        caps |= DeviceCapability::Keyboard;
    }
    if mask & DEV_POINTER != 0 {
        caps |= DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll;
        if matches!(role, EisRole::Sender { .. }) {
            caps |= DeviceCapability::PointerAbsolute;
        }
    }
    if mask & DEV_TOUCHSCREEN != 0 && matches!(role, EisRole::Sender { .. }) {
        caps |= DeviceCapability::Touch;
    }
    caps
}

impl Ri3 {
    /// Creates an EIS socketpair for a portal session, attaches the server end to calloop, and returns the client fd.
    pub fn eis_connect(&mut self, role: EisRole) -> Result<OwnedFd, String> {
        if self.eis.has_session(role.session()) {
            return Err("session already has an active EIS connection".into());
        }
        let (server, client) = UnixStream::pair().map_err(|err| format!("socketpair failed: {err}"))?;
        server.set_nonblocking(true).map_err(|err| format!("nonblocking failed: {err}"))?;
        let context = eis::Context::new(server).map_err(|err| format!("EIS context failed: {err}"))?;
        self.eis.next_id += 1;
        let id = self.eis.next_id;
        let source = EisSource(EisRequestSource::new(context, 1));
        let token = self
            .loop_handle
            .insert_source(source, move |event, connection, state| match (event, connection.as_mut()) {
                (Some(event), Some(conn)) => Ok(state.eis_event(id, event, conn)),
                _ => {
                    state.eis_source_ended(id);
                    Ok(PostAction::Remove)
                }
            })
            .map_err(|err| format!("cannot register EIS source: {err}"))?;
        tracing::info!(id, session = role.session(), "EIS client connected");
        self.eis.clients.push(EisClient {
            id,
            role,
            token: Some(token),
            connection: None,
            seat: None,
            keyboard: None,
            pointer: None,
            pointer_abs: None,
            touch: None,
            emulating: false,
            last_sequence: 0,
            region_origin: (0, 0),
            receiver_keys: Vec::new(),
            receiver_buttons: Vec::new(),
            scroll: PendingScroll::default(),
            touch_dirty: false,
            binds: 0,
        });
        Ok(client.into())
    }

    /// Disconnects and removes every EIS client belonging to `session`.
    pub fn eis_disconnect_session(&mut self, session: &str) {
        let ids: Vec<u64> = self.eis.clients.iter().filter(|c| c.role.session() == session).map(|c| c.id).collect();
        for id in ids {
            self.eis_drop_client(id, true);
        }
    }

    /// Forgets a client whose source reis removed without an event: its handshake failed.
    fn eis_source_ended(&mut self, id: u64) {
        if self.eis.clients.iter().any(|c| c.id == id) {
            tracing::warn!(id, "EIS client failed the handshake, disconnected");
            self.eis_drop_client(id, false);
        }
    }

    fn eis_drop_client(&mut self, id: u64, notify: bool) {
        let Some(pos) = self.eis.clients.iter().position(|c| c.id == id) else { return };
        let mut client = self.eis.clients.remove(pos);
        if let Some(token) = client.token.take() {
            self.loop_handle.remove(token);
        }
        if let Some(conn) = client.connection.take()
            && notify
        {
            if client.emulating {
                Self::stop_emulating_devices(&mut client);
            }
            conn.disconnected(DisconnectReason::Disconnected, None);
            let _ = conn.flush();
        }
        match &client.role {
            EisRole::Sender { session, .. } => {
                self.remote_desktop_release_held(session);
            }
            EisRole::Receiver { session, .. } => {
                if self.input_capture.active_session() == Some(session.as_str()) {
                    tracing::info!(id, session = %session, "EIS receiver disconnected during active capture, releasing");
                    self.deactivate_input_capture(true);
                }
            }
        }
    }

    fn eis_event(
        &mut self,
        id: u64,
        event: Result<EisRequestSourceEvent, reis::Error>,
        connection: &mut Connection,
    ) -> PostAction {
        let event = match event {
            Ok(event) => event,
            Err(err) => {
                // reis has told the client why (`disconnected`), except when it closed the socket itself.
                if matches!(&err, reis::Error::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof) {
                    tracing::debug!(id, "EIS client closed its socket");
                } else {
                    tracing::warn!(id, %err, "disconnecting EIS client");
                }
                self.eis_drop_client(id, false);
                return PostAction::Remove;
            }
        };
        match event {
            EisRequestSourceEvent::Connected => self.eis_connected(id, connection),
            EisRequestSourceEvent::Request(request) => self.eis_request(id, request, connection),
        }
    }

    fn eis_connected(&mut self, id: u64, connection: &mut Connection) -> PostAction {
        let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) else {
            return PostAction::Remove;
        };
        if connection.context_type() != client.role.expected_context_type() {
            tracing::warn!(
                id,
                got = ?connection.context_type(),
                expected = ?client.role.expected_context_type(),
                "EIS client used the wrong context type"
            );
            connection.disconnected(DisconnectReason::Protocol, Some("unexpected context_type for this portal"));
            let _ = connection.flush();
            self.eis_drop_client(id, false);
            return PostAction::Remove;
        }
        let caps = seat_capabilities(&client.role);
        let seat = connection.add_seat(Some("default"), caps);
        let _ = connection.flush();
        client.connection = Some(connection.clone());
        client.seat = Some(seat);
        PostAction::Continue
    }

    fn eis_request(&mut self, id: u64, request: EisRequest, connection: &mut Connection) -> PostAction {
        match request {
            EisRequest::Disconnect => {
                tracing::info!(id, "EIS client disconnected");
                self.eis_drop_client(id, false);
                return PostAction::Remove;
            }
            EisRequest::Bind(bind) => {
                let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) else { return PostAction::Remove };
                client.binds += 1;
                if client.binds > MAX_BINDS_PER_CLIENT {
                    tracing::warn!(id, "disconnecting EIS client that binds its seat too often");
                    connection.disconnected(DisconnectReason::Protocol, Some("too many seat binds"));
                    let _ = connection.flush();
                    self.eis_drop_client(id, false);
                    return PostAction::Remove;
                }
                self.eis_bind(id, bind.seat, bind.capabilities, connection);
            }
            EisRequest::DeviceClosed(closed) => {
                closed.device.remove();
                let _ = connection.flush();
                let mut receiver_session = None;
                if let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) {
                    if client.keyboard.as_ref() == Some(&closed.device) {
                        client.receiver_keys.clear();
                        client.keyboard = None;
                    }
                    if client.pointer.as_ref() == Some(&closed.device) {
                        client.receiver_buttons.clear();
                        client.pointer = None;
                    }
                    if client.pointer_abs.as_ref() == Some(&closed.device) {
                        client.pointer_abs = None;
                    }
                    if client.touch.as_ref() == Some(&closed.device) {
                        client.touch = None;
                    }
                    if let EisRole::Receiver { session, .. } = &client.role {
                        receiver_session = Some(session.clone());
                    }
                }
                if let Some(session) = receiver_session {
                    self.sync_active_capture_devices(&session);
                }
            }
            EisRequest::DeviceStopEmulating(_) => {
                if let Some(EisRole::Sender { session, .. }) = self.eis.clients.iter().find(|c| c.id == id).map(|c| c.role.clone()) {
                    self.remote_desktop_release_held(&session);
                }
            }
            EisRequest::DeviceStartEmulating(_) | EisRequest::Ready(_) | EisRequest::RequestDevice(_) => {}
            EisRequest::Frame(_) => self.eis_flush_sender_frame(id),
            EisRequest::PointerMotion(ev) => {
                if let Some(session) = self.eis_sender_session(id) {
                    self.remote_desktop_pointer_motion(&session, f64::from(ev.dx), f64::from(ev.dy));
                }
            }
            EisRequest::PointerMotionAbsolute(ev) => {
                if let Some((session, origin)) = self.eis_sender_session_and_origin(id) {
                    self.remote_desktop_pointer_motion_absolute_logical(
                        &session,
                        f64::from(ev.dx_absolute) + f64::from(origin.0),
                        f64::from(ev.dy_absolute) + f64::from(origin.1),
                    );
                }
            }
            EisRequest::Button(ev) => {
                if let Some(session) = self.eis_sender_session(id) {
                    self.remote_desktop_pointer_button(&session, ev.button, ev.state == EisButtonState::Press);
                }
            }
            EisRequest::ScrollDelta(ev) => {
                if ev.dx.is_finite()
                    && ev.dy.is_finite()
                    && let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id)
                {
                    let max = crate::mouse::MAX_SCROLL_DELTA;
                    client.scroll.dx = (client.scroll.dx + f64::from(ev.dx)).clamp(-max, max);
                    client.scroll.dy = (client.scroll.dy + f64::from(ev.dy)).clamp(-max, max);
                    client.scroll.has_data = true;
                }
            }
            EisRequest::ScrollDiscrete(ev) => {
                if let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) {
                    let max = crate::mouse::MAX_SCROLL_V120;
                    client.scroll.v120_x = client.scroll.v120_x.saturating_add(ev.discrete_dx).clamp(-max, max);
                    client.scroll.v120_y = client.scroll.v120_y.saturating_add(ev.discrete_dy).clamp(-max, max);
                    client.scroll.has_data = true;
                }
            }
            EisRequest::ScrollStop(ev) => {
                if let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) {
                    client.scroll.stop_x |= ev.x;
                    client.scroll.stop_y |= ev.y;
                    client.scroll.has_data = true;
                }
            }
            EisRequest::ScrollCancel(ev) => {
                if let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) {
                    client.scroll.stop_x |= ev.x;
                    client.scroll.stop_y |= ev.y;
                    client.scroll.has_data = true;
                }
            }
            EisRequest::KeyboardKey(ev) => {
                if let Some(session) = self.eis_sender_session(id) {
                    self.remote_desktop_keyboard_keycode(&session, ev.key, ev.state == EisKeyState::Press);
                }
            }
            EisRequest::TouchDown(ev) => {
                if let Some((session, origin)) = self.eis_sender_session_and_origin(id) {
                    self.remote_desktop_touch_down_logical(
                        &session,
                        ev.touch_id,
                        f64::from(ev.x) + f64::from(origin.0),
                        f64::from(ev.y) + f64::from(origin.1),
                    );
                    if let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) {
                        client.touch_dirty = true;
                    }
                }
            }
            EisRequest::TouchMotion(ev) => {
                if let Some((session, origin)) = self.eis_sender_session_and_origin(id) {
                    self.remote_desktop_touch_motion_logical(
                        &session,
                        ev.touch_id,
                        f64::from(ev.x) + f64::from(origin.0),
                        f64::from(ev.y) + f64::from(origin.1),
                    );
                    if let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) {
                        client.touch_dirty = true;
                    }
                }
            }
            EisRequest::TouchUp(ev) => {
                if let Some(session) = self.eis_sender_session(id) {
                    self.remote_desktop_touch_up(&session, ev.touch_id);
                    if let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) {
                        client.touch_dirty = true;
                    }
                }
            }
            EisRequest::TouchCancel(_) => {
                if let Some(session) = self.eis_sender_session(id) {
                    self.remote_desktop_touch_cancel(&session);
                    if let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) {
                        client.touch_dirty = false;
                    }
                }
            }
            EisRequest::TextKeysym(ev) => {
                if let Some(session) = self.eis_sender_session(id) {
                    self.remote_desktop_keyboard_keysym(&session, ev.keysym, ev.state == EisKeyState::Press);
                }
            }
            EisRequest::TextUtf8(ev) => {
                if let Some(session) = self.eis_sender_session(id) {
                    self.remote_desktop_type_utf8(&session, &ev.text);
                }
            }
        }
        PostAction::Continue
    }

    fn eis_sender_session(&self, id: u64) -> Option<String> {
        self.eis.clients.iter().find(|c| c.id == id).and_then(|c| match &c.role {
            EisRole::Sender { session, .. } => Some(session.clone()),
            EisRole::Receiver { .. } => None,
        })
    }

    fn eis_sender_session_and_origin(&self, id: u64) -> Option<(String, (i32, i32))> {
        self.eis.clients.iter().find(|c| c.id == id).and_then(|c| match &c.role {
            EisRole::Sender { session, .. } => Some((session.clone(), c.region_origin)),
            EisRole::Receiver { .. } => None,
        })
    }

    fn eis_flush_sender_frame(&mut self, id: u64) {
        let Some((session, scroll, touch_dirty)) = self.eis.clients.iter_mut().find(|c| c.id == id).and_then(|c| {
            let EisRole::Sender { session, .. } = &c.role else { return None };
            let scroll = std::mem::take(&mut c.scroll);
            let touch_dirty = std::mem::take(&mut c.touch_dirty);
            Some((session.clone(), scroll, touch_dirty))
        }) else {
            return;
        };
        if scroll.has_data {
            let max_delta = crate::mouse::MAX_SCROLL_DELTA;
            let max_v120 = crate::mouse::MAX_SCROLL_V120;
            let mut frame = AxisFrame::new(InputTime::now());
            if scroll.v120_x != 0 || scroll.v120_y != 0 {
                let vx = scroll.v120_x.clamp(-max_v120, max_v120);
                let vy = scroll.v120_y.clamp(-max_v120, max_v120);
                frame = frame.source(AxisSource::Wheel);
                if vx != 0 {
                    frame = frame.v120(Axis::Horizontal, vx).value(Axis::Horizontal, f64::from(vx) * 15.0 / 120.0);
                }
                if vy != 0 {
                    frame = frame.v120(Axis::Vertical, vy).value(Axis::Vertical, f64::from(vy) * 15.0 / 120.0);
                }
            } else {
                frame = frame.source(AxisSource::Finger);
                if scroll.dx.is_finite() && scroll.dx != 0.0 {
                    frame = frame.value(Axis::Horizontal, scroll.dx.clamp(-max_delta, max_delta));
                }
                if scroll.dy.is_finite() && scroll.dy != 0.0 {
                    frame = frame.value(Axis::Vertical, scroll.dy.clamp(-max_delta, max_delta));
                }
                if scroll.stop_x {
                    frame = frame.stop(Axis::Horizontal);
                }
                if scroll.stop_y {
                    frame = frame.stop(Axis::Vertical);
                }
            }
            self.remote_desktop_pointer_axis_frame(&session, frame);
        }
        if touch_dirty {
            self.remote_desktop_touch_frame(&session);
        }
    }

    /// Creates/removes EIS virtual devices when the client binds or unbinds seat capabilities.
    fn eis_bind(&mut self, id: u64, seat: Seat, requested: BitFlags<DeviceCapability>, connection: &mut Connection) {
        let Some(role) = self.eis.clients.iter().find(|c| c.id == id).map(|c| c.role.clone()) else { return };
        let allowed = seat_capabilities(&role) & requested;
        let raw_regions = match &role {
            EisRole::Sender { session, .. } => self.remote_desktop_regions(session),
            EisRole::Receiver { .. } => self.eis_output_regions(),
        };
        let (origin, regions) = normalize_regions(&raw_regions);
        let keymap = self.seat.get_keyboard().map(|k| k.keymap_file());
        let modifiers = self.serialized_modifiers();
        let time = now_micros();

        let Some(client) = self.eis.clients.iter_mut().find(|c| c.id == id) else { return };
        client.region_origin = origin;

        // Keyboard device.
        let want_kbd = allowed.contains(DeviceCapability::Keyboard);
        if want_kbd && client.keyboard.is_none() {
            let device = seat.add_device(Some("ri3-keyboard"), DeviceType::Virtual, BitFlags::from(DeviceCapability::Keyboard), |dev| {
                if let Some(kbd) = dev.interface::<eis::Keyboard>()
                    && let Some(keymap) = &keymap
                    && let Err(err) = keymap.with_fd(false, |fd, size| kbd.keymap(KeymapType::Xkb, size as u32, fd))
                {
                    tracing::warn!(%err, "cannot send keymap to EIS client");
                }
            });
            device.resumed();
            if client.emulating {
                device.start_emulating(client.last_sequence);
                if let Some(iface) = device.interface::<eis::Keyboard>() {
                    let (depressed, latched, locked, group) = modifiers;
                    connection.with_next_serial(|serial| iface.modifiers(serial, depressed, locked, latched, group));
                }
            }
            client.keyboard = Some(device);
        } else if !want_kbd && let Some(dev) = client.keyboard.take() {
            if client.emulating {
                if !client.receiver_keys.is_empty()
                    && let Some(iface) = dev.interface::<eis::Keyboard>()
                {
                    for key in client.receiver_keys.drain(..) {
                        iface.key(key, EisKeyState::Released);
                    }
                    dev.frame(time);
                }
                dev.stop_emulating();
            }
            client.receiver_keys.clear();
            dev.remove();
        }

        // Relative pointer device (Pointer + Button + Scroll).
        let rel_caps = allowed & (DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll);
        let want_rel = rel_caps.contains(DeviceCapability::Pointer)
            || (!allowed.contains(DeviceCapability::PointerAbsolute) && !rel_caps.is_empty());
        if want_rel && client.pointer.is_none() {
            let device = seat.add_device(Some("ri3-pointer"), DeviceType::Virtual, rel_caps, |_| {});
            device.resumed();
            if client.emulating {
                device.start_emulating(client.last_sequence);
            }
            client.pointer = Some(device);
        } else if !want_rel && let Some(dev) = client.pointer.take() {
            if client.emulating {
                if !client.receiver_buttons.is_empty()
                    && let Some(iface) = dev.interface::<eis::Button>()
                {
                    for button in client.receiver_buttons.drain(..) {
                        iface.button(button, EisButtonState::Released);
                    }
                    dev.frame(time);
                }
                dev.stop_emulating();
            }
            client.receiver_buttons.clear();
            dev.remove();
        }

        // Absolute pointer device (for RemoteDesktop sender clients).
        let abs_caps = allowed & (DeviceCapability::PointerAbsolute | DeviceCapability::Button | DeviceCapability::Scroll);
        let want_abs = allowed.contains(DeviceCapability::PointerAbsolute);
        if want_abs && client.pointer_abs.is_none() {
            let device = seat.add_device(Some("ri3-pointer-absolute"), DeviceType::Virtual, abs_caps, |dev| {
                add_regions(dev, &regions);
            });
            device.resumed();
            client.pointer_abs = Some(device);
        } else if !want_abs && let Some(dev) = client.pointer_abs.take() {
            dev.remove();
        }

        // Touchscreen device (for RemoteDesktop sender clients).
        let want_touch = allowed.contains(DeviceCapability::Touch);
        if want_touch && client.touch.is_none() {
            let device = seat.add_device(
                Some("ri3-touchscreen"),
                DeviceType::Virtual,
                BitFlags::from(DeviceCapability::Touch),
                |dev| add_regions(dev, &regions),
            );
            device.resumed();
            client.touch = Some(device);
        } else if !want_touch && let Some(dev) = client.touch.take() {
            dev.remove();
        }

        let _ = connection.flush();
        if let EisRole::Receiver { session, .. } = &role {
            self.sync_active_capture_devices(session);
        }
    }

    /// Updates local focus or deactivates InputCapture when the active receiver's bound devices change.
    fn sync_active_capture_devices(&mut self, session: &str) {
        if self.input_capture.active_session() != Some(session) {
            return;
        }
        let granted = self
            .input_capture
            .sessions
            .iter()
            .find(|s| s.session == session)
            .map_or(0, |s| s.capabilities);
        if (granted & self.eis.ready_receiver_capabilities(session)) == 0 {
            self.deactivate_input_capture(true);
        } else {
            self.update_keyboard_focus();
            self.refresh_pointer_focus();
        }
    }

    /// Recreates EIS keyboard devices with the current seat keymap after a layout change.
    pub fn eis_update_keymap(&mut self) {
        let Some(keymap) = self.seat.get_keyboard().map(|k| k.keymap_file()) else { return };
        let modifiers = self.serialized_modifiers();
        let time = now_micros();
        for client in &mut self.eis.clients {
            if client.keyboard.is_none() {
                continue;
            }
            let (Some(seat), Some(conn)) = (&client.seat, &client.connection) else { continue };
            if client.emulating {
                if !client.receiver_keys.is_empty()
                    && let Some(kbd) = &client.keyboard
                    && let Some(iface) = kbd.interface::<eis::Keyboard>()
                {
                    for key in client.receiver_keys.drain(..) {
                        iface.key(key, EisKeyState::Released);
                    }
                    kbd.frame(time);
                }
                if let Some(kbd) = &client.keyboard {
                    kbd.stop_emulating();
                }
            }
            if let Some(old) = client.keyboard.take() {
                old.remove();
            }
            let device = seat.add_device(
                Some("ri3-keyboard"),
                DeviceType::Virtual,
                BitFlags::from(DeviceCapability::Keyboard),
                |dev| {
                    if let Some(kbd) = dev.interface::<eis::Keyboard>()
                        && let Err(err) = keymap.with_fd(false, |fd, size| kbd.keymap(KeymapType::Xkb, size as u32, fd))
                    {
                        tracing::warn!(%err, "cannot send updated keymap to EIS client");
                    }
                },
            );
            device.resumed();
            if client.emulating {
                device.start_emulating(client.last_sequence);
                if let Some(iface) = device.interface::<eis::Keyboard>() {
                    let (depressed, latched, locked, group) = modifiers;
                    conn.with_next_serial(|serial| iface.modifiers(serial, depressed, locked, latched, group));
                }
            }
            client.keyboard = Some(device);
            let _ = conn.flush();
        }
    }

    pub fn eis_output_regions(&self) -> Vec<RawEisRegion> {
        self.space
            .outputs()
            .filter_map(|o| {
                let geo = self.space.output_geometry(o)?;
                Some(RawEisRegion {
                    x: geo.loc.x,
                    y: geo.loc.y,
                    width: geo.size.w.max(1) as u32,
                    height: geo.size.h.max(1) as u32,
                    scale: o.current_scale().fractional_scale() as f32,
                    mapping_id: None,
                })
            })
            .collect()
    }

    // ----- Receiver (InputCapture) forwarding -----

    /// Starts sending captured input events to the receiver EIS client of `session`.
    pub fn eis_start_emulating(&mut self, session: &str, sequence: u32, modifiers: (u32, u32, u32, u32)) {
        for client in &mut self.eis.clients {
            if !matches!(&client.role, EisRole::Receiver { session: s, .. } if s == session) {
                continue;
            }
            client.emulating = true;
            client.last_sequence = sequence;
            if let Some(kbd) = &client.keyboard {
                kbd.start_emulating(sequence);
                if let Some(iface) = kbd.interface::<eis::Keyboard>()
                    && let Some(conn) = &client.connection
                {
                    let (depressed, latched, locked, group) = modifiers;
                    conn.with_next_serial(|serial| iface.modifiers(serial, depressed, locked, latched, group));
                }
            }
            if let Some(ptr) = &client.pointer {
                ptr.start_emulating(sequence);
            }
            if let Some(conn) = &client.connection {
                let _ = conn.flush();
            }
        }
    }

    /// Releases any captured keys/buttons and stops emulating on the receiver EIS client of `session`.
    pub fn eis_stop_emulating(&mut self, session: &str) {
        for client in &mut self.eis.clients {
            if !matches!(&client.role, EisRole::Receiver { session: s, .. } if s == session) {
                continue;
            }
            if client.emulating {
                Self::stop_emulating_devices(client);
                if let Some(conn) = &client.connection {
                    let _ = conn.flush();
                }
            }
        }
    }

    fn stop_emulating_devices(client: &mut EisClient) {
        let time = now_micros();
        if !client.receiver_keys.is_empty()
            && let Some(kbd) = &client.keyboard
            && let Some(iface) = kbd.interface::<eis::Keyboard>()
        {
            for key in client.receiver_keys.drain(..) {
                iface.key(key, EisKeyState::Released);
            }
            kbd.frame(time);
        }
        client.receiver_keys.clear();
        if !client.receiver_buttons.is_empty()
            && let Some(ptr) = &client.pointer
            && let Some(iface) = ptr.interface::<eis::Button>()
        {
            for button in client.receiver_buttons.drain(..) {
                iface.button(button, EisButtonState::Released);
            }
            ptr.frame(time);
        }
        client.receiver_buttons.clear();
        if let Some(kbd) = &client.keyboard {
            kbd.stop_emulating();
        }
        if let Some(ptr) = &client.pointer {
            ptr.stop_emulating();
        }
        client.emulating = false;
    }

    /// Forwards a captured keyboard event to the receiver EIS client of `session`.
    pub fn eis_send_key(&mut self, session: &str, evdev_key: u32, pressed: bool, modifiers: (u32, u32, u32, u32)) {
        let time = now_micros();
        for client in &mut self.eis.clients {
            if !client.emulating || !matches!(&client.role, EisRole::Receiver { session: s, .. } if s == session) {
                continue;
            }
            let Some(kbd) = &client.keyboard else { continue };
            let Some(iface) = kbd.interface::<eis::Keyboard>() else { continue };
            if pressed {
                if !client.receiver_keys.contains(&evdev_key) {
                    client.receiver_keys.push(evdev_key);
                }
            } else {
                client.receiver_keys.retain(|&k| k != evdev_key);
            }
            iface.key(evdev_key, if pressed { EisKeyState::Press } else { EisKeyState::Released });
            kbd.frame(time);
            if let Some(conn) = &client.connection {
                let (depressed, latched, locked, group) = modifiers;
                conn.with_next_serial(|serial| iface.modifiers(serial, depressed, locked, latched, group));
                let _ = conn.flush();
            }
        }
    }

    /// Forwards a captured relative pointer motion event to the receiver EIS client of `session`.
    pub fn eis_send_motion_relative(&mut self, session: &str, dx: f64, dy: f64) {
        let time = now_micros();
        for client in &mut self.eis.clients {
            if !client.emulating || !matches!(&client.role, EisRole::Receiver { session: s, .. } if s == session) {
                continue;
            }
            let Some(ptr) = &client.pointer else { continue };
            let Some(iface) = ptr.interface::<eis::Pointer>() else { continue };
            iface.motion_relative(dx as f32, dy as f32);
            ptr.frame(time);
            if let Some(conn) = &client.connection {
                let _ = conn.flush();
            }
        }
    }

    /// Forwards a captured pointer button event to the receiver EIS client of `session`.
    pub fn eis_send_button(&mut self, session: &str, button: u32, pressed: bool) {
        let time = now_micros();
        for client in &mut self.eis.clients {
            if !client.emulating || !matches!(&client.role, EisRole::Receiver { session: s, .. } if s == session) {
                continue;
            }
            let Some(ptr) = &client.pointer else { continue };
            let Some(iface) = ptr.interface::<eis::Button>() else { continue };
            if pressed {
                if !client.receiver_buttons.contains(&button) {
                    client.receiver_buttons.push(button);
                }
            } else {
                client.receiver_buttons.retain(|&b| b != button);
            }
            iface.button(button, if pressed { EisButtonState::Press } else { EisButtonState::Released });
            ptr.frame(time);
            if let Some(conn) = &client.connection {
                let _ = conn.flush();
            }
        }
    }

    /// Forwards a captured scroll frame to the receiver EIS client of `session`.
    pub fn eis_send_scroll(&mut self, session: &str, frame: &AxisFrame) {
        let time = now_micros();
        for client in &mut self.eis.clients {
            if !client.emulating || !matches!(&client.role, EisRole::Receiver { session: s, .. } if s == session) {
                continue;
            }
            let Some(ptr) = &client.pointer else { continue };
            let Some(iface) = ptr.interface::<eis::Scroll>() else { continue };
            let mut sent = false;
            if let Some((vx, vy)) = frame.v120
                && (vx != 0 || vy != 0)
            {
                iface.scroll_discrete(vx, vy);
                sent = true;
            } else if frame.axis.0 != 0.0 || frame.axis.1 != 0.0 {
                iface.scroll(frame.axis.0 as f32, frame.axis.1 as f32);
                sent = true;
            }
            if frame.stop.0 || frame.stop.1 {
                iface.scroll_stop(u32::from(frame.stop.0), u32::from(frame.stop.1), 0);
                sent = true;
            }
            if sent {
                ptr.frame(time);
                if let Some(conn) = &client.connection {
                    let _ = conn.flush();
                }
            }
        }
    }
}

fn add_regions(device: &Device, regions: &[EisRegion]) {
    let raw = device.device();
    for region in regions {
        if let Some(mapping_id) = &region.mapping_id {
            raw.region_mapping_id(mapping_id);
        }
        raw.region(region.offset_x, region.offset_y, region.width, region.height, region.scale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_regions_shifts_negative_monitor_positions() {
        let raw = vec![
            RawEisRegion { x: -1920, y: -100, width: 1920, height: 1080, scale: 1.0, mapping_id: None },
            RawEisRegion { x: 0, y: 0, width: 1920, height: 1080, scale: 2.0, mapping_id: Some("1".into()) },
        ];
        let (origin, norm) = normalize_regions(&raw);
        assert_eq!(origin, (-1920, -100));
        assert_eq!(norm[0].offset_x, 0);
        assert_eq!(norm[0].offset_y, 0);
        assert_eq!(norm[1].offset_x, 1920);
        assert_eq!(norm[1].offset_y, 100);
        // Incoming absolute coordinate (2020, 200) + origin (-1920, -100) maps back to logical (100, 100).
        assert_eq!((2020 + origin.0, 200 + origin.1), (100, 100));
    }

    #[test]
    fn normalize_regions_keeps_non_negative_positions() {
        let raw = vec![
            RawEisRegion { x: 0, y: 0, width: 1280, height: 720, scale: 1.0, mapping_id: None },
            RawEisRegion { x: 1280, y: 0, width: 1280, height: 720, scale: 1.0, mapping_id: None },
        ];
        let (origin, norm) = normalize_regions(&raw);
        assert_eq!(origin, (0, 0));
        assert_eq!(norm[0].offset_x, 0);
        assert_eq!(norm[1].offset_x, 1280);
    }

    /// Sends `bytes` with `fds` attached (`SCM_RIGHTS`), as a client of an EIS socket could.
    fn send_with_fds(socket: &UnixStream, bytes: &[u8], fds: &[std::os::fd::BorrowedFd<'_>]) -> rustix::io::Result<usize> {
        use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
        let mut space = vec![std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(fds.len()))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        assert!(ancillary.push(SendAncillaryMessage::ScmRights(fds)));
        sendmsg(socket, &[std::io::IoSlice::new(bytes)], &mut ancillary, SendFlags::NOSIGNAL)
    }

    /// How many descriptors of this process are an end of the pipe `inode` (other tests running at the same time
    /// cannot change that).
    fn pipe_fds(inode: u64) -> usize {
        let target = format!("pipe:[{inode}]");
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| std::fs::read_link(entry.path()).is_ok_and(|link| link.as_os_str() == target.as_str()))
            .count()
    }

    #[test]
    fn eis_server_refuses_client_fds_and_keeps_none() {
        use std::io::Write;
        use std::os::fd::AsFd;

        let (pipe_r, mut pipe_w) = std::io::pipe().unwrap();
        let inode = rustix::fs::fstat(&pipe_r).unwrap().st_ino;
        assert_eq!(pipe_fds(inode), 2);
        // Plain bytes of these lengths and messages carrying the same descriptor 8 times take turns, sent while the
        // server reads: the first descriptors come in the first read, at the end of one read's 32 KiB, or later.
        for plain in [0, 1, 100, 2047, 2048, 40_000, 100_000] {
            let (server, client) = UnixStream::pair().unwrap();
            let context = eis::Context::new(server).unwrap();
            std::thread::scope(|scope| {
                let pipe_r = &pipe_r;
                scope.spawn(move || {
                    let chunk = vec![0u8; plain];
                    let fds = [pipe_r.as_fd(); 8];
                    // Four rounds: until read, descriptors in flight count against RLIMIT_NOFILE of every process of
                    // the user (this one's, and those of the desktop the tests run on, unless in a user namespace).
                    for _ in 0..4 {
                        if (&client).write_all(&chunk).is_err() || send_with_fds(&client, b"x", &fds).is_err() {
                            break;
                        }
                    }
                });
                let error = loop {
                    match context.read() {
                        Ok(_) => assert_eq!(pipe_fds(inode), 2, "the server got a descriptor of the client"),
                        Err(err) => break err,
                    }
                };
                assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
                assert_eq!(pipe_fds(inode), 2, "the server got a descriptor of the client");
                // Hang up, which ends the client's writes.
                drop(context);
            });
        }
        // No copy is left anywhere, here or queued in a socket: with this read end closed, nobody can read the pipe. The
        // last copies may go a moment later: the kernel's collector of descriptors in flight runs on its own, and a child
        // that another test forked holds every descriptor until it runs its program.
        drop(pipe_r);
        let start = std::time::Instant::now();
        let error = loop {
            match pipe_w.write(b"x") {
                Err(err) => break err,
                Ok(_) if start.elapsed() < std::time::Duration::from_secs(5) => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Ok(_) => panic!("a copy of the pipe's read end is still open"),
            }
        };
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn eis_server_read_is_bounded_while_client_floods() {
        use std::io::Write;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let (server, client) = UnixStream::pair().unwrap();
        let context = eis::Context::new(server).unwrap();
        let stop = AtomicBool::new(false);
        let written = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let chunk = [0u8; 4096];
                while !stop.load(Ordering::Relaxed) {
                    if (&client).write_all(&chunk).is_err() {
                        break;
                    }
                    written.fetch_add(chunk.len(), Ordering::Relaxed);
                }
            });
            // Let the client put more than one read's worth into the socket; on a busy machine its thread may start late.
            let start = std::time::Instant::now();
            while written.load(Ordering::Relaxed) < 64 * 1024 && start.elapsed() < std::time::Duration::from_secs(10) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let reads: Vec<usize> = (0..200).map(|_| context.read().unwrap()).collect();
            stop.store(true, Ordering::Relaxed);
            client.shutdown(std::net::Shutdown::Both).unwrap();
            assert!(reads.iter().all(|&n| n <= 32 * 1024), "one read() took more than 32 KiB: {reads:?}");
            assert!(reads.contains(&(32 * 1024)), "the client did not keep the socket full: {reads:?}");
        });
    }

    #[test]
    fn eis_source_ends_with_none_when_the_handshake_fails() {
        use smithay::reexports::calloop::EventLoop;
        use std::os::fd::AsFd;

        let (pipe_r, _pipe_w) = std::io::pipe().unwrap();
        let inode = rustix::fs::fstat(&pipe_r).unwrap().st_ino;
        let mut event_loop: EventLoop<Vec<&str>> = EventLoop::try_new().unwrap();
        let (server, client) = UnixStream::pair().unwrap();
        let source = EisSource(EisRequestSource::new(eis::Context::new(server).unwrap(), 1));
        event_loop
            .handle()
            .insert_source(source, |event, _, seen| {
                seen.push(match event {
                    Some(Ok(_)) => "event",
                    Some(Err(_)) => "error",
                    None => "ended",
                });
                Ok(PostAction::Continue)
            })
            .unwrap();
        // Descriptors instead of the handshake: reis removes the source without an event of its own.
        send_with_fds(&client, b"x", &[pipe_r.as_fd()]).unwrap();
        let mut seen = Vec::new();
        event_loop.dispatch(Some(std::time::Duration::from_secs(5)), &mut seen).unwrap();
        assert_eq!(seen, ["ended"]);
        assert_eq!(pipe_fds(inode), 2);
    }

    /// What an [`EisSource`] reported, for the tests below.
    #[derive(Default)]
    struct Seen {
        events: Vec<String>,
        devices: Vec<Device>,
        seats: Vec<Seat>,
        connection: Option<Connection>,
    }

    /// Runs `event_loop` until the source has ended, or for at most 10 s.
    fn dispatch_until_ended(event_loop: &mut smithay::reexports::calloop::EventLoop<Seen>, seen: &mut Seen) {
        dispatch_until(event_loop, seen, |seen| seen.events.iter().any(|e| e == "ended"));
    }

    /// Runs `event_loop` until `done`, or for at most 10 s.
    fn dispatch_until(
        event_loop: &mut smithay::reexports::calloop::EventLoop<Seen>,
        seen: &mut Seen,
        done: impl Fn(&Seen) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !done(seen) && std::time::Instant::now() < deadline {
            event_loop.dispatch(Some(std::time::Duration::from_millis(100)), seen).unwrap();
        }
    }

    /// Inserts an [`EisSource`] that gives a connecting client a seat with `caps` and, when it binds, the device
    /// `add_device` makes, and records what happens.
    fn insert_test_source(
        event_loop: &smithay::reexports::calloop::EventLoop<Seen>,
        server: UnixStream,
        caps: BitFlags<DeviceCapability>,
        add_device: impl Fn(&Seat) -> Device + 'static,
    ) {
        let source = EisSource(EisRequestSource::new(eis::Context::new(server).unwrap(), 1));
        event_loop
            .handle()
            .insert_source(source, move |event, connection, seen: &mut Seen| {
                match (event, connection.as_mut()) {
                    (Some(Ok(EisRequestSourceEvent::Connected)), Some(conn)) => {
                        let _ = conn.add_seat(Some("default"), caps);
                        let _ = conn.flush();
                        seen.connection = Some(conn.clone());
                    }
                    (Some(Ok(EisRequestSourceEvent::Request(EisRequest::Bind(bind)))), Some(conn)) => {
                        let device = add_device(&bind.seat);
                        device.resumed();
                        let _ = conn.flush();
                        seen.devices.push(device);
                        seen.seats.push(bind.seat);
                    }
                    (Some(Ok(_)), _) => {}
                    (Some(Err(err)), _) => seen.events.push(err.to_string()),
                    (None, _) => seen.events.push("ended".into()),
                }
                Ok(PostAction::Continue)
            })
            .unwrap();
    }

    fn add_pointer(seat: &Seat) -> Device {
        seat.add_device(Some("pointer"), DeviceType::Virtual, BitFlags::from(DeviceCapability::Pointer), |_| {})
    }

    fn add_keyboard(seat: &Seat, keymap: std::os::fd::BorrowedFd<'_>) -> Device {
        seat.add_device(Some("keyboard"), DeviceType::Virtual, BitFlags::from(DeviceCapability::Keyboard), |dev| {
            if let Some(keyboard) = dev.interface::<eis::Keyboard>() {
                keyboard.keymap(KeymapType::Xkb, 1, keymap);
            }
        })
    }

    /// A sender in a thread of its own that binds `caps` when it gets the seat, then reads on, or stops reading if
    /// `read_on` is false.
    struct BindingClient {
        thread: std::thread::JoinHandle<()>,
        stop: std::sync::mpsc::Sender<()>,
        socket: UnixStream,
    }

    impl BindingClient {
        /// Ends the client (also while it waits for the server) and its thread.
        fn end(self) {
            drop(self.stop);
            let _ = self.socket.shutdown(std::net::Shutdown::Both);
            self.thread.join().unwrap();
        }
    }

    fn spawn_binding_client(client: UnixStream, caps: BitFlags<DeviceCapability>, read_on: bool) -> BindingClient {
        use reis::ei::handshake::ContextType;
        use reis::event::EiEvent;

        let socket = client.try_clone().unwrap();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let context = reis::ei::Context::new(client).unwrap();
            let (conn, events) = context.handshake_blocking("test", ContextType::Sender).unwrap();
            for event in events {
                match event {
                    Ok(EiEvent::SeatAdded(ev)) => {
                        ev.seat.bind_capabilities(caps);
                        let _ = conn.flush();
                        if !read_on {
                            break;
                        }
                    }
                    Ok(EiEvent::Disconnected(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let _ = stopped.recv();
        });
        BindingClient { thread, stop, socket }
    }

    /// How many descriptors of this process are the memfd `name`.
    fn memfds(name: &str) -> usize {
        let target = format!("/memfd:{name} (deleted)");
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| std::fs::read_link(entry.path()).is_ok_and(|link| link.as_os_str() == target.as_str()))
            .count()
    }

    #[test]
    fn eis_server_drops_a_client_that_does_not_read() {
        use smithay::reexports::calloop::EventLoop;
        use std::io::Write;

        let mut event_loop: EventLoop<Seen> = EventLoop::try_new().unwrap();
        let (server, mut client) = UnixStream::pair().unwrap();
        let context = eis::Context::new(server).unwrap();
        let source = EisSource(EisRequestSource::new(context.clone(), 1));
        event_loop
            .handle()
            .insert_source(source, |event, _, seen: &mut Seen| {
                seen.events.push(match event {
                    Some(Ok(_)) => "event".into(),
                    Some(Err(err)) => err.to_string(),
                    None => "ended".into(),
                });
                Ok(PostAction::Continue)
            })
            .unwrap();
        // 8 MiB of messages for a client that reads none of them.
        let handshake = context.handshake();
        for _ in 0..8 * 1024 * 1024 / 20 / 1024 {
            for _ in 0..1024 {
                handshake.handshake_version(1);
            }
            let _ = context.flush();
        }
        // The server wakes up by itself, ends the client and stops taking anything from it.
        let mut seen = Seen::default();
        dispatch_until_ended(&mut event_loop, &mut seen);
        assert_eq!(seen.events, ["ended"]);
        let error = context.read().unwrap_err();
        assert!(error.to_string().contains("does not read"), "{error}");
        assert_eq!(client.write(b"x").unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn eis_server_drops_a_client_that_sends_events_without_frames() {
        use reis::ei::handshake::ContextType;
        use reis::event::EiEvent;
        use smithay::reexports::calloop::EventLoop;

        let mut event_loop: EventLoop<Seen> = EventLoop::try_new().unwrap();
        let (server, client) = UnixStream::pair().unwrap();
        insert_test_source(&event_loop, server, BitFlags::from(DeviceCapability::Pointer), add_pointer);
        let sender = std::thread::spawn(move || {
            let context = reis::ei::Context::new(client).unwrap();
            let (conn, events) = context.handshake_blocking("test", ContextType::Sender).unwrap();
            for event in events {
                match event {
                    Ok(EiEvent::SeatAdded(ev)) => {
                        ev.seat.bind_capabilities(BitFlags::from(DeviceCapability::Pointer));
                        let _ = conn.flush();
                    }
                    Ok(EiEvent::DeviceResumed(ev)) => {
                        ev.device.device().start_emulating(conn.serial(), 1);
                        let pointer = ev.device.interface::<reis::ei::Pointer>().unwrap();
                        // Motion without ever a frame.
                        for _ in 0..10_000 {
                            pointer.motion_relative(1.0, 0.0);
                        }
                        while let Err(rustix::io::Errno::AGAIN) = conn.flush() {
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                    }
                    Ok(EiEvent::Disconnected(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        let mut seen = Seen::default();
        dispatch_until_ended(&mut event_loop, &mut seen);
        assert_eq!(seen.devices.len(), 1);
        assert!(seen.events.first().is_some_and(|e| e.contains("Too many requests without a frame")), "{:?}", seen.events);
        drop(event_loop);
        sender.join().unwrap();
    }

    #[test]
    fn eis_server_drops_a_client_that_leaves_file_descriptors_unread() {
        use smithay::reexports::calloop::EventLoop;
        use std::io::Write;
        use std::os::fd::AsFd;

        const KEYMAP: &str = "ri3-test-keymap-unread";
        let keymap = rustix::fs::memfd_create(KEYMAP, rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let mut event_loop: EventLoop<Seen> = EventLoop::try_new().unwrap();
        let (server, client) = UnixStream::pair().unwrap();
        let mut fill = server.try_clone().unwrap();
        let keymap_fd = keymap.try_clone().unwrap();
        insert_test_source(&event_loop, server, BitFlags::from(DeviceCapability::Keyboard), move |seat| {
            add_keyboard(seat, keymap_fd.as_fd())
        });
        let client = spawn_binding_client(client, BitFlags::from(DeviceCapability::Keyboard), false);
        let mut seen = Seen::default();
        dispatch_until(&mut event_loop, &mut seen, |seen| !seen.devices.is_empty());
        assert_eq!(seen.devices.len(), 1);
        // The client reads nothing more: fill its socket, then send it keymaps, as a keyboard layout change would.
        fill.set_nonblocking(true).unwrap();
        while fill.write(&[0; 4096]).is_ok() {}
        let (seat, conn) = (seen.seats[0].clone(), seen.connection.clone().unwrap());
        for _ in 0..32 {
            add_keyboard(&seat, keymap.as_fd()).resumed();
            let _ = conn.flush();
        }
        assert!(memfds(KEYMAP) <= 1 + 8, "the server keeps {} copies of the keymap", memfds(KEYMAP) - 1);
        dispatch_until_ended(&mut event_loop, &mut seen);
        assert!(
            seen.events.first().is_some_and(|e| e.contains("does not read the file descriptors")),
            "{:?}",
            seen.events
        );
        drop((seat, conn, seen, event_loop));
        client.end();
        assert_eq!(memfds(KEYMAP), 1, "the server keeps copies of the keymap");
    }

    #[test]
    fn eis_server_survives_a_descriptor_it_cannot_duplicate() {
        use smithay::reexports::calloop::EventLoop;
        use std::os::fd::AsFd;

        // Running out of descriptors would break the tests running beside this one: it runs in a process of its own.
        const CHILD: &str = "RI3_EIS_TEST_NO_DESCRIPTORS";
        if std::env::var_os(CHILD).is_none() {
            let name = "eis::tests::eis_server_survives_a_descriptor_it_cannot_duplicate";
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--test-threads=1"])
                .env(CHILD, "1")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while child.try_wait().unwrap().is_none() {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let out = child.wait_with_output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}{stderr}");
            return;
        }
        let keymap = rustix::fs::memfd_create("ri3-test-keymap", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let mut event_loop: EventLoop<Seen> = EventLoop::try_new().unwrap();
        let (server, client) = UnixStream::pair().unwrap();
        insert_test_source(&event_loop, server, BitFlags::from(DeviceCapability::Keyboard), move |seat| {
            // Not one descriptor left for the copy of the keymap.
            let mut taken = Vec::new();
            while let Ok(file) = std::fs::File::open("/dev/null") {
                taken.push(file);
            }
            add_keyboard(seat, keymap.as_fd())
        });
        let client = spawn_binding_client(client, BitFlags::from(DeviceCapability::Keyboard), true);
        let mut seen = Seen::default();
        dispatch_until_ended(&mut event_loop, &mut seen);
        assert_eq!(seen.devices.len(), 1);
        assert!(
            seen.events.first().is_some_and(|e| e.contains("cannot duplicate a file descriptor")),
            "{:?}",
            seen.events
        );
        client.end();
    }

    /// A raw ei message to the `ei_handshake` object (id 0).
    fn handshake_message(opcode: u32, args: &[u8]) -> Vec<u8> {
        let mut message = 0u64.to_ne_bytes().to_vec();
        message.extend((16 + args.len() as u32).to_ne_bytes());
        message.extend(opcode.to_ne_bytes());
        message.extend(args);
        message
    }

    /// `ei_handshake.handshake_version(version)`.
    fn handshake_version(version: u32) -> Vec<u8> {
        handshake_message(0, &version.to_ne_bytes())
    }

    /// `ei_handshake.interface_version(name, version)`.
    fn interface_version(name: &str, version: u32) -> Vec<u8> {
        let mut args = (name.len() as u32 + 1).to_ne_bytes().to_vec();
        args.extend(name.as_bytes());
        args.push(0);
        while !args.len().is_multiple_of(4) {
            args.push(0);
        }
        args.extend(version.to_ne_bytes());
        handshake_message(4, &args)
    }

    #[test]
    fn eis_handshake_takes_only_versions_there_are() {
        use smithay::reexports::calloop::EventLoop;
        use std::io::Write;

        let cases = [
            ("handshake version 1", vec![handshake_version(1)], false),
            ("handshake version 0", vec![handshake_version(0)], true),
            ("handshake version 2", vec![handshake_version(2)], true),
            ("interface version 1", vec![handshake_version(1), interface_version("ei_callback", 1)], false),
            ("interface version 0", vec![handshake_version(1), interface_version("ei_callback", 0)], true),
        ];
        for (case, messages, ends) in cases {
            let mut event_loop: EventLoop<Seen> = EventLoop::try_new().unwrap();
            let (server, mut client) = UnixStream::pair().unwrap();
            insert_test_source(&event_loop, server, BitFlags::from(DeviceCapability::Pointer), add_pointer);
            for message in messages {
                client.write_all(&message).unwrap();
            }
            let mut seen = Seen::default();
            for _ in 0..5 {
                event_loop.dispatch(Some(std::time::Duration::from_millis(20)), &mut seen).unwrap();
            }
            assert_eq!(seen.events.iter().any(|e| e == "ended"), ends, "{case}: {:?}", seen.events);
        }
    }
}
