//! One client's connection, as it passes through the keeper.
//!
//! Every message is read, its object ids translated between the two sides, and passed on. On the way the keeper
//! remembers what the client's objects are made of. When the compositor is replaced, [`Connection::restart`]
//! creates them again on the new one, in the order the client did:
//!
//! 1. The globals. The new compositor numbers them its own way; the client keeps the names it knows.
//! 2. All objects that still exist and the state they were given, and whatever those depend on.
//! 3. Windows, panels and lock screens have to ask for a size before they may show anything. Once the compositor
//!    answered, every surface gets the contents it had.
//!
//! The client sees none of that, only what could happen at any time: its windows lose the focus and get it back,
//! menus close, outputs announce themselves again. What it sends meanwhile waits.
//!
//! A window whose size does not come within a second (see `stop_waiting`) does not hold up the client's others. The
//! client draws it as before, but the compositor has to hear an answer to a size before its first picture, or it ends
//! the client. So until the size comes, the keeper keeps what the client shows there to itself (`late_size`).

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::rc::Rc;

use wayland_client::Proxy;
use wayland_client::backend::protocol::{AllowNull, ArgumentType, Interface, MessageDesc};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::protocol::wl_display::WlDisplay;
use wayland_client::protocol::wl_pointer::WlPointer;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::WpPresentationFeedback;

use crate::object::{Detail, Ids, Kept, Keymap, Object, Request, SERVER_IDS, Shell, Surface, Value};
use crate::protocols::{Keep, farewell, global, keep};
use crate::wire::{self, Arg, Header};

/// `wl_display.delete_id`, the opcode of the event that frees a client's id.
const DELETE_ID: u16 = 1;

/// Messages on their way out, with the file descriptors they carry.
#[derive(Default)]
pub struct Outbox {
    pub bytes: Vec<u8>,
    pub fds: VecDeque<Rc<OwnedFd>>,
    /// For each descriptor, where in the whole stream the message carrying it starts.
    pub fd_positions: VecDeque<u64>,
    /// Bytes sent so far.
    pub sent: u64,
}

impl Outbox {
    pub fn write(&mut self, object: u32, opcode: u16, args: &[Arg]) {
        let position = self.sent + self.bytes.len() as u64;
        wire::write(object, opcode, args, &mut self.bytes, &mut self.fds);
        self.fd_positions.resize(self.fds.len(), position);
    }

    /// A message whose arguments are only numbers, as it came (`body` without its header).
    fn write_numbers(&mut self, object: u32, opcode: u16, body: &[u8]) {
        let size = ((wire::HEADER + body.len()) as u32) << 16 | u32::from(opcode);
        self.bytes.reserve(wire::HEADER + body.len());
        self.bytes.extend_from_slice(&object.to_ne_bytes());
        self.bytes.extend_from_slice(&size.to_ne_bytes());
        self.bytes.extend_from_slice(body);
    }

    /// A message whose arguments are these words: ids and numbers.
    fn write_words(&mut self, object: u32, opcode: u16, words: &[u32]) {
        let size = ((wire::HEADER + 4 * words.len()) as u32) << 16 | u32::from(opcode);
        self.bytes.reserve(wire::HEADER + 4 * words.len());
        self.bytes.extend_from_slice(&object.to_ne_bytes());
        self.bytes.extend_from_slice(&size.to_ne_bytes());
        for word in words {
            self.bytes.extend_from_slice(&word.to_ne_bytes());
        }
    }
}

/// A global as both sides know it.
struct Global {
    /// Its name for the client.
    name: u32,
    /// Its name on the compositor; `None` while it is not known to exist there.
    server_name: Option<u32>,
    interface: &'static Interface,
    version: u32,
    /// The client was told that it is gone, for example a monitor that was unplugged. Its place stays taken: nothing the
    /// client still has of it may ever speak again. GTK frees a monitor without destroying its `wl_output`, so an event
    /// for that one is the end of the app.
    removed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Live,
    /// Waiting for the new compositor's globals.
    Globals,
    /// Waiting for the sizes of windows.
    Sizes,
}

pub struct Connection {
    pub to_client: Outbox,
    pub to_server: Outbox,
    client: Ids,
    server: Ids,
    display: Rc<Object>,
    globals: Vec<Global>,
    made: u64,
    epoch: u32,
    phase: Phase,
    /// The keeper's own `wl_display.sync` on the compositor.
    barrier: Option<Rc<Object>>,
    /// Windows whose size the restart still waits for.
    unsized_shells: Vec<Rc<Object>>,
    /// Some window got no size in time since the last restart (see `late_size`): only then destroyed buffers are looked at.
    any_late: bool,
    /// Objects the client destroyed that had to be made again because others need them.
    leftovers: Vec<Rc<Object>>,
    /// Who offers what to paste: data devices with the source that was set on them.
    selections: Vec<(Rc<Object>, Rc<Object>)>,
    /// The same after a restart, with the source the keeper offers in the client's place.
    stand_ins: Vec<(Rc<Object>, Rc<Object>, Rc<Object>)>,
    /// What the client is dragging.
    drag: Option<Rc<Object>>,
    /// Timeline points nobody else will signal anymore.
    pub signals: Vec<(Rc<OwnedFd>, u64)>,
    /// Sandboxes whose sockets the keeper is to listen on from now on.
    pub sandboxes: Vec<crate::object::SandboxListener>,
    /// Why the compositor ended the connection; nothing more comes after what is in `to_client`.
    pub error: Option<String>,
}

type Outcome = Result<(), String>;

impl Connection {
    pub fn new() -> Connection {
        let display = Rc::new(Object::new(WlDisplay::interface(), 1, 0, 0));
        display.client_id.set(1);
        display.server_id.set(1);
        let mut connection = Connection {
            to_client: Outbox::default(),
            to_server: Outbox::default(),
            client: Ids::default(),
            server: Ids::default(),
            display: display.clone(),
            globals: Vec::new(),
            made: 0,
            epoch: 0,
            phase: Phase::Live,
            barrier: None,
            unsized_shells: Vec::new(),
            any_late: false,
            leftovers: Vec::new(),
            selections: Vec::new(),
            stand_ins: Vec::new(),
            drag: None,
            signals: Vec::new(),
            sandboxes: Vec::new(),
            error: None,
        };
        connection.client.insert(1, display.clone());
        connection.server.insert(1, display);
        connection
    }

    /// Whether the client's messages can be handled; while a restart is going on they have to wait.
    pub fn is_live(&self) -> bool {
        self.phase == Phase::Live
    }

    /// Whether the compositor answered the restart so far, and the keeper waits for the sizes of windows.
    pub fn waits_for_sizes(&self) -> bool {
        self.phase == Phase::Sizes
    }

    // ---- Requests ----

    /// Handles a request: `body` is the message without its header.
    pub fn request(&mut self, header: Header, body: &[u8], fds: &mut VecDeque<OwnedFd>) -> Outcome {
        let target = self.client.get(header.object).cloned().ok_or_else(|| format!("no object {}", header.object))?;
        let desc = target.interface.requests.get(header.opcode as usize);
        let desc = desc.ok_or_else(|| format!("{target:?} has no request {}", header.opcode))?;
        if let Some(outcome) = self.frame_request(&target, header.opcode, desc, body) {
            return outcome;
        }
        let context = |err| format!("{target:?}.{}: {err}", desc.name);
        let args = wire::parse(desc, body, fds).map_err(|err| context(format!("{err:?}")))?;

        let mut values = Vec::with_capacity(args.len());
        let mut new_id = None;
        for arg in args {
            values.push(match arg {
                Arg::Object(0) => Value::Object(None),
                Arg::Object(id) => {
                    let object = self.client.get(id).cloned();
                    Value::Object(Some(object.ok_or_else(|| context(format!("no object {id}")))?))
                }
                Arg::NewId(id) => {
                    new_id = Some(id);
                    Value::Itself
                }
                other => Value::Plain(other),
            });
        }
        let request = Request { target: target.clone(), opcode: header.opcode, args: values };
        match new_id {
            Some(id) => self.create(id, desc, request).map_err(context),
            None => {
                self.change(desc, request);
                Ok(())
            }
        }
    }

    /// The requests of every picture, passed on as they are instead of taken apart into values first: a surface's
    /// contents, damage and commit, its frame callback and presentation feedback. What `change` and `create` would do
    /// with them, which handle all else (`None`).
    fn frame_request(&mut self, target: &Rc<Object>, opcode: u16, desc: &MessageDesc, body: &[u8]) -> Option<Outcome> {
        let malformed = || Err(format!("{target:?}.{}: {:?}", desc.name, wire::Malformed::Argument));
        if std::ptr::eq(target.interface, WpPresentation::interface()) && desc.name == "feedback" {
            let (Some(surface), Some(id)) = (wire::word(body, 0), wire::word(body, 4)) else { return Some(malformed()) };
            let surface = self.client.get(surface).cloned().filter(|_| surface != 0)?;
            let creation = Request { target: target.clone(), opcode, args: vec![Value::Object(Some(surface.clone())), Value::Itself] };
            return Some(self.made(id, desc, creation).map(|object| {
                let (target_id, surface_id) = (target.server_id.get(), surface.server_id.get());
                if target_id != 0 && surface_id != 0 {
                    let id = self.on_server(&object);
                    self.to_server.write_words(target_id, opcode, &[surface_id, id]);
                } else {
                    object.lost.set(true);
                }
            }));
        }
        if !std::ptr::eq(target.interface, WlSurface::interface()) {
            return None;
        }
        let server_id = target.server_id.get();
        match desc.name {
            // Numbers only, damage is everything after a restart (see `keep`).
            "damage" | "damage_buffer" | "offset" => {
                let Ok(body) = wire::numbers(desc, body) else { return Some(malformed()) };
                if server_id != 0 {
                    self.to_server.write_numbers(server_id, opcode, body);
                }
            }
            "attach" => {
                let (Some(buffer), Some(x), Some(y)) = (wire::word(body, 0), wire::word(body, 4), wire::word(body, 8)) else {
                    return Some(malformed());
                };
                let buffer = match buffer {
                    0 => None,
                    id => match self.client.get(id) {
                        Some(buffer) => Some(buffer.clone()),
                        None => return Some(Err(format!("{target:?}.attach: no object {id}"))),
                    },
                };
                // Without the buffer on the compositor (or the surface) nothing goes there, as `send` does.
                let buffer_id = buffer.as_ref().map_or(Some(0), |b| Some(b.server_id.get()).filter(|id| *id != 0));
                target.surface(|s| s.pending = Some(buffer));
                if let (1.., Some(buffer_id)) = (server_id, buffer_id)
                    && (!self.any_late || waits_for_size(target).is_none())
                {
                    self.to_server.write_words(server_id, opcode, &[buffer_id, x, y]);
                }
            }
            "commit" => {
                self.committed(target);
                // Without its contents a window or panel may commit, a lock screen not even that.
                let locked = self.any_late && waits_for_size(target).is_some_and(|shell| shell.is("ext_session_lock_surface_v1"));
                if server_id != 0 && !locked {
                    self.to_server.write_numbers(server_id, opcode, &[]);
                }
            }
            "frame" => {
                let Some(id) = wire::word(body, 0) else { return Some(malformed()) };
                let creation = Request { target: target.clone(), opcode, args: vec![Value::Itself] };
                return Some(self.made(id, desc, creation).map(|object| {
                    if server_id != 0 {
                        let id = self.on_server(&object);
                        self.to_server.write_words(server_id, opcode, &[id]);
                    } else {
                        object.lost.set(true);
                    }
                }));
            }
            _ => return None,
        }
        Some(Ok(()))
    }

    /// An object that `creation` makes, with the client's `id`, for [`Connection::frame_request`]: as `create` does,
    /// without the message to the compositor.
    fn made(&mut self, id: u32, desc: &MessageDesc, creation: Request) -> Result<Rc<Object>, String> {
        let interface = desc.child_interface.expect("a request that makes an object of a known interface");
        self.made += 1;
        let object = Rc::new(Object::new(interface, creation.target.version, self.made, self.epoch));
        object.client_id.set(id);
        if !self.client.insert(id, object.clone()) {
            return Err(format!("{:?}.{}: id {id} is not free", creation.target, desc.name));
        }
        *object.creation.borrow_mut() = Some(creation);
        Ok(object)
    }

    /// Gives an object made by [`Connection::made`] its id on the compositor, the one it has for the client if that is
    /// free there. Returns it.
    fn on_server(&mut self, object: &Rc<Object>) -> u32 {
        let id = self.server.free(object.client_id.get());
        object.server_id.set(id);
        self.server.insert(id, object.clone());
        id
    }

    /// A request that makes an object.
    fn create(&mut self, id: u32, desc: &'static MessageDesc, mut request: Request) -> Outcome {
        let (interface, version) = match desc.child_interface {
            Some(interface) => (interface, request.target.version),
            // wl_registry.bind names the interface in its arguments.
            None => {
                let [Value::Plain(name), Value::Plain(interface), Value::Plain(version), _] = &request.args[..] else {
                    return Err("unexpected arguments".into());
                };
                let interface = interface.string().and_then(global).ok_or("an unknown interface")?;
                let (name, version) = (name.number().unwrap_or_default(), version.number().unwrap_or_default());
                request.args[0] = Value::Global(name);
                (interface, version)
            }
        };
        self.made += 1;
        let object = Rc::new(Object::new(interface, version, self.made, self.epoch));
        object.client_id.set(id);
        if !self.client.insert(id, object.clone()) {
            return Err(format!("id {id} is not free"));
        }
        if object.is("wp_security_context_v1") {
            // ri3 never hears of it, nor gets its descriptors: the keeper listens on the sandbox's socket itself.
            let fds: Vec<Rc<OwnedFd>> =
                request.args.iter().filter_map(|v| if let Value::Plain(Arg::Fd(fd)) = v { Some(fd.clone()) } else { None }).collect();
            let [listen, close] = <[Rc<OwnedFd>; 2]>::try_from(fds).map_err(|_| "a sandbox without its descriptors")?;
            let listener = crate::object::SandboxListener { listen, close, sandbox: Default::default() };
            *object.detail.borrow_mut() = Detail::Sandbox(Some(listener));
            object.lost.set(true);
            return Ok(());
        }
        self.link(&object, &request);
        *object.creation.borrow_mut() = Some(request);
        self.create_on_server(&object, id);
        if object.lost.get() && object.is("xdg_popup") {
            // Its parent is gone, so it cannot open.
            self.event(&object, "popup_done", &[]);
        }
        Ok(())
    }

    /// Notes how a new object relates to others.
    fn link(&mut self, object: &Rc<Object>, creation: &Request) {
        let objects: Vec<&Rc<Object>> =
            creation.args.iter().filter_map(|v| if let Value::Object(Some(o)) = v { Some(o) } else { None }).collect();
        match object.interface.name {
            "xdg_surface" | "zwlr_layer_surface_v1" | "ext_session_lock_surface_v1" => {
                let Some(surface) = objects.first() else { return };
                object.shell(|shell| {
                    shell.surface = Rc::downgrade(surface);
                    shell.ready = !object.is("xdg_surface");
                });
                surface.surface(|s| s.shell = Rc::downgrade(object));
            }
            "xdg_toplevel" => {
                // A new window asks for its size like any other.
                creation.target.shell(|shell| (shell.ready, shell.late) = (true, false));
            }
            "wl_subsurface" => {
                if let [surface, parent, ..] = objects[..] {
                    surface.surface(|s| s.parent = Rc::downgrade(parent));
                }
            }
            "wp_linux_drm_syncobj_surface_v1" => {
                if let Some(surface) = objects.first() {
                    surface.surface(|s| s.sync = Rc::downgrade(object));
                }
            }
            _ => {}
        }
    }

    /// A request to an object that makes no other.
    fn change(&mut self, desc: &'static MessageDesc, request: Request) {
        let Request { target, opcode, mut args } = request;
        if desc.is_destructor && target.is("wl_buffer") && self.holds(&target) {
            // The compositor has not seen it yet, and is to show it once the size comes (see `late_size`). The client
            // may destroy it before it was given back, as long as it leaves its memory as it is.
            target.ended.set(true);
            self.confirm_end(&target);
            self.leftovers.push(target);
            return;
        }
        let forward = match (target.interface.name, desc.name) {
            ("wl_surface", "attach") => {
                if let Some(Value::Object(buffer)) = args.first() {
                    target.surface(|s| s.pending = Some(buffer.clone()));
                }
                waits_for_size(&target).is_none()
            }
            ("wl_surface", "commit") => {
                self.committed(&target);
                // Without its contents a window or panel may commit, a lock screen not even that.
                !waits_for_size(&target).is_some_and(|shell| shell.is("ext_session_lock_surface_v1"))
            }
            (_, "ack_configure") => {
                let serial = args.first().and_then(number).unwrap_or_default();
                target.shell(|shell| shell.acknowledge(serial)).unwrap_or(true)
            }
            ("wl_shm_pool", "resize") => {
                // The pool has its last size from the start when it is made again.
                if let (Some(creation), Some(size)) = (&mut *target.creation.borrow_mut(), args.first()) {
                    creation.args[2] = size.clone();
                }
                true
            }
            ("zwp_linux_buffer_params_v1", "create") => {
                *target.detail.borrow_mut() = Detail::Params(Some(args.clone()));
                true
            }
            ("wp_linux_drm_syncobj_surface_v1", "set_acquire_point" | "set_release_point") => {
                if let Detail::Sync(sync) = &mut *target.detail.borrow_mut() {
                    sync.pending.retain(|(o, _)| *o != opcode);
                    sync.pending.push((opcode, args.clone()));
                }
                // They go with the contents, which wait.
                let surface = target.creation.borrow().as_ref().and_then(|c| c.args.iter().find_map(as_object).cloned());
                surface.is_none_or(|surface| waits_for_size(&surface).is_none())
            }
            ("wl_data_device" | "zwp_primary_selection_device_v1", "set_selection") => {
                self.selections.retain(|(device, _)| !Rc::ptr_eq(device, &target));
                self.stand_ins.retain(|(device, ..)| !Rc::ptr_eq(device, &target));
                if let Some(Value::Object(Some(source))) = args.first() {
                    self.selections.push((target.clone(), source.clone()));
                }
                true
            }
            ("zwp_text_input_v3", "commit") => {
                if let Detail::TextInput(text_input) = &mut *target.detail.borrow_mut() {
                    text_input.commits += 1;
                }
                true
            }
            ("zwp_input_method_v2", "commit") => {
                if let (Detail::InputMethod(input_method), Some(serial)) = (&*target.detail.borrow(), args.first_mut()) {
                    let count = number(serial).unwrap_or_default().wrapping_sub(input_method.before);
                    *serial = Value::Plain(Arg::Number(count));
                }
                true
            }
            // The registry it names is gone, as if it had a destructor of its own.
            ("wl_fixes", "destroy_registry") => {
                if let Some(Value::Object(Some(registry))) = args.first() {
                    let registry = registry.clone();
                    self.send(&target, opcode, &args, None);
                    self.destroyed(&registry);
                }
                false
            }
            ("wp_security_context_v1", name) => {
                let text = match args.first() {
                    Some(Value::Plain(Arg::Str(Some(text)))) => Some(String::from_utf8_lossy(text).into_owned()),
                    _ => None,
                };
                if let Detail::Sandbox(pending) = &mut *target.detail.borrow_mut() {
                    match (name, pending.as_mut()) {
                        ("set_sandbox_engine", Some(p)) => p.sandbox.engine = text,
                        ("set_app_id", Some(p)) => p.sandbox.app_id = text,
                        ("set_instance_id", Some(p)) => p.sandbox.instance_id = text,
                        ("commit", Some(_)) => self.sandboxes.extend(pending.take()),
                        _ => {}
                    }
                }
                false
            }
            ("wl_data_device", "start_drag") => {
                self.drag = args.iter().find_map(|a| match a {
                    Value::Object(Some(source)) if source.is("wl_data_source") => Some(source.clone()),
                    _ => None,
                });
                true
            }
            _ => true,
        };
        if !desc.is_destructor {
            let keep = keep(target.interface.name, desc.name);
            let how = match keep {
                Keep::Last(key) => Some((Some(key), false)),
                Keep::LastLate(key) => Some((Some(key), true)),
                Keep::All => Some((None, false)),
                Keep::AllLate | Keep::AboutLate => Some((None, true)),
                Keep::Nothing => None,
            };
            if let Some((key, late)) = how {
                let mut kept = target.kept.borrow_mut();
                if keep == Keep::AboutLate {
                    let about = args.first().and_then(as_object);
                    kept.retain(|k| k.opcode != opcode || !same(k.args.first().and_then(as_object), about));
                } else {
                    kept.retain(|k| key.is_none() || k.key != key);
                }
                kept.push(Kept { key, late, opcode, args: args.clone() });
            }
        }
        if forward {
            self.send(&target, opcode, &args, None);
        }
        if desc.is_destructor {
            self.destroyed(&target);
        }
    }

    /// The client destroyed an object.
    fn destroyed(&mut self, object: &Rc<Object>) {
        object.ended.set(true);
        if object.is("xdg_toplevel") {
            // The parent xdg_surface no longer has a role; do not commit or wait for a configure on it.
            if let Some(creation) = &*object.creation.borrow() {
                creation.target.shell(|shell| shell.ready = false);
            }
            // Its icon goes with it, see `Keep::AboutLate`.
            let about = |k: &Kept| same(k.args.first().and_then(as_object), Some(object));
            for manager in self.client.iter().filter(|o| o.is("xdg_toplevel_icon_manager_v1")) {
                manager.kept.borrow_mut().retain(|k| !about(k));
            }
        }
        self.selections.retain(|(device, source)| !Rc::ptr_eq(device, object) && !Rc::ptr_eq(source, object));
        let stand_in = self.stand_ins.iter().position(|(_, source, _)| Rc::ptr_eq(source, object));
        if let Some((.., own)) = stand_in.map(|i| self.stand_ins.swap_remove(i)) {
            self.send(&own, own.request("destroy"), &[], None);
        }
        let id = object.client_id.get();
        if id >= SERVER_IDS {
            // Such ids are free for the compositor again without further notice.
            self.client.remove(id);
            object.client_id.set(0);
            if object.server_id.get() >= SERVER_IDS {
                self.server.remove(object.server_id.get());
            }
        } else if object.server_id.get() == 0 {
            self.confirm_end(object);
        }
    }

    /// The compositor is done with what a client offered to paste or dragged.
    fn forget_source(&mut self, source: &Rc<Object>) {
        self.stand_ins.retain(|(_, _, own)| !Rc::ptr_eq(own, source));
        self.selections.retain(|(_, s)| !Rc::ptr_eq(s, source));
        self.drag.take_if(|s| Rc::ptr_eq(s, source));
        let mentions = |value: &Value| matches!(value, Value::Object(Some(o)) if Rc::ptr_eq(o, source));
        for device in self.client.iter() {
            device.kept.borrow_mut().retain(|k| !k.args.iter().any(mentions));
        }
    }

    /// Tells the client that an object's id is free.
    fn confirm_end(&mut self, object: &Rc<Object>) {
        let id = object.client_id.replace(0);
        if id != 0 && id < SERVER_IDS {
            self.client.remove(id);
            // `wl_display.delete_id`, without looking for it by name.
            self.to_client.write_words(1, DELETE_ID, &[id]);
        }
    }

    fn committed(&mut self, surface: &Rc<Object>) {
        let Some((pending, sync)) = surface.surface(|s| {
            s.committed = true;
            (s.pending.take(), s.sync.upgrade())
        }) else {
            return;
        };
        let Some(buffer) = pending else {
            if let Some(sync) = sync
                && let Detail::Sync(points) = &mut *sync.detail.borrow_mut()
            {
                points.pending.clear();
            }
            return;
        };
        if let Some(buffer) = &buffer {
            *buffer.detail.borrow_mut() = Detail::Buffer { busy: true };
        }
        // What waits for a late size never reaches the compositor, nor does the picture from before the restart: what
        // it replaces is given back here, or the client would wait for that in vain (with explicit sync, for its
        // release point).
        let late = self.any_late && waits_for_size(surface).is_some();
        if let Some(sync) = &sync
            && let Detail::Sync(points) = &mut *sync.detail.borrow_mut()
        {
            if buffer.is_some() {
                let release = sync.request("set_release_point");
                if late && let Some(point) = points.committed.iter().find(|(o, _)| *o == release).and_then(|(_, args)| timeline_fd(args)) {
                    self.signals.push(point);
                }
                points.committed = std::mem::take(&mut points.pending);
                if let Some((timeline, point)) = points.committed.iter().find(|(o, _)| *o == release).and_then(|(_, args)| timeline_point(args)) {
                    *timeline.detail.borrow_mut() = Detail::Timeline(point);
                }
            } else {
                points.pending.clear();
                points.committed.clear();
            }
        }
        let (old, shell) = surface
            .surface(|s| {
                let old = std::mem::replace(&mut s.buffer, buffer);
                let unmapped = old.is_some() && s.buffer.is_none();
                let shell = if unmapped {
                    s.committed = false;
                    s.shell.upgrade()
                } else {
                    None
                };
                (old, shell)
            })
            .unwrap_or((None, None));
        if let Some(shell) = shell {
            shell.kept.borrow_mut().retain(|k| k.key != Some("set_window_geometry"));
            // Taken off the screen, it asks for a size anew, which the client knows.
            shell.shell(|s| s.late = false);
        }
        let busy = |b: &Object| matches!(*b.detail.borrow(), Detail::Buffer { busy: true });
        if let Some(old) = old.filter(|old| late && sync.is_none() && busy(old) && !self.is_shown(old)) {
            *old.detail.borrow_mut() = Detail::Buffer { busy: false };
            self.event(&old, "release", &[]);
        }
        if !self.leftovers.is_empty() {
            self.drop_leftovers();
        }
    }

    /// Whether a buffer is what the client shows, or is about to, where that waits for a late size.
    fn holds(&self, buffer: &Rc<Object>) -> bool {
        if !self.any_late {
            return false;
        }
        let is_it = |b: Option<&Rc<Object>>| b.is_some_and(|b| Rc::ptr_eq(b, buffer));
        self.client.iter().filter(|o| waits_for_size(o).is_some()).any(|surface| {
            surface.surface(|s| is_it(s.buffer.as_ref()) || is_it(s.pending.as_ref().and_then(Option::as_ref))) == Some(true)
        })
    }

    // ---- Events ----

    /// Handles an event: `body` is the message without its header.
    pub fn server_event(&mut self, header: Header, body: &[u8], fds: &mut VecDeque<OwnedFd>) -> Outcome {
        // Events for objects that just went away are normal.
        let Some(target) = self.server.get(header.object).cloned() else { return Ok(()) };
        let desc = target.interface.events.get(header.opcode as usize);
        let desc = desc.ok_or_else(|| format!("{target:?} has no event {}", header.opcode))?;
        if let Some(outcome) = self.frame_event(&target, header.opcode, desc, body) {
            return outcome;
        }
        let context = |err| format!("{target:?}.{}: {err}", desc.name);
        let mut args = wire::parse(desc, body, fds).map_err(|err| context(format!("{err:?}")))?;

        if self.barrier.as_ref().is_some_and(|b| Rc::ptr_eq(b, &target)) {
            self.barrier = None;
            self.globals_known();
            return Ok(());
        }
        match (target.interface.name, desc.name) {
            ("wl_display", "delete_id") => {
                let id = args.first().and_then(Arg::number).unwrap_or_default();
                if let Some(object) = self.server.remove(id) {
                    object.server_id.set(0);
                    self.confirm_end(&object);
                }
                return Ok(());
            }
            ("wl_display", "error") => {
                let object = if let Some(Arg::Object(id)) = args.first() { self.server.get(*id) } else { None };
                let message = args.last().and_then(Arg::string).unwrap_or_default();
                self.error = Some(format!("{object:?}: {message}"));
            }
            ("wl_registry", "global") => {
                self.global_announced(&target, &args);
                return Ok(());
            }
            ("wl_registry", "global_remove") => {
                let name = args.first().and_then(Arg::number);
                // Every registry of the client hears of it, so it is looked up until the next restart.
                let Some(global) = self.globals.iter_mut().find(|g| g.server_name == name) else { return Ok(()) };
                global.removed = true;
                args = vec![Arg::Number(global.name)];
            }
            ("wl_buffer", "release") => {
                // After a restart the compositor may release contents the client has back already.
                let was = target.detail.replace(Detail::Buffer { busy: false });
                if matches!(was, Detail::Buffer { busy: false }) {
                    return Ok(());
                }
            }
            (_, "configure") if matches!(*target.detail.borrow(), Detail::Shell(_)) => {
                // The serial comes first in all of these.
                let serial = args.first().and_then(Arg::number).unwrap_or_default();
                target.shell(|shell| shell.serials.push_back(serial));
            }
            ("wl_pointer" | "wl_keyboard", "enter") | ("wl_touch", "down") => {
                let surface = args.iter().find_map(|a| if let Arg::Object(id) = a { self.server.get(*id) } else { None });
                let serial = args.first().and_then(Arg::number).unwrap_or_default();
                let focus = surface.cloned().map(|surface| (surface, serial));
                match &mut *target.detail.borrow_mut() {
                    Detail::Keyboard(keyboard) => keyboard.focus = focus,
                    detail => *detail = Detail::Focus(focus),
                }
            }
            ("wl_pointer" | "wl_keyboard", "leave") | ("wl_touch", "up" | "cancel") => match &mut *target.detail.borrow_mut() {
                Detail::Keyboard(keyboard) => keyboard.focus = None,
                detail => *detail = Detail::Focus(None),
            },
            ("wl_keyboard", "keymap") => {
                // The next compositor sends the keymap the client has: parsing it again costs an app milliseconds before
                // it can draw its window after a restart, and Xwayland compiles it and has every X11 app read the
                // keyboard anew. Only then are keymaps compared: one compositor sends a new one only when it changed.
                if let [Arg::Number(format), Arg::Fd(file), Arg::Number(size)] = args.as_slice()
                    && let Detail::Keyboard(keyboard) = &mut *target.detail.borrow_mut()
                {
                    let had = keyboard.keymap.replace(Keymap { format: *format, file: file.clone(), size: *size, epoch: self.epoch });
                    let is_same = |had: &Keymap| had.format == *format && had.size == *size && same_contents(&had.file, file, *size);
                    if had.is_some_and(|had| had.epoch != self.epoch && is_same(&had)) {
                        return Ok(());
                    }
                }
            }
            ("wl_data_device", event @ ("enter" | "leave")) => *target.detail.borrow_mut() = Detail::DraggedOver(event == "enter"),
            ("zwp_text_input_v3", "enter" | "leave" | "done") => {
                if let Detail::TextInput(text_input) = &mut *target.detail.borrow_mut() {
                    match (desc.name, args.first_mut()) {
                        ("enter", Some(Arg::Object(id))) => text_input.surface = self.server.get(*id).cloned(),
                        ("done", Some(Arg::Number(commits))) => *commits = commits.wrapping_add(text_input.before),
                        _ => text_input.surface = None,
                    }
                }
            }
            ("zwp_input_method_v2", event) => {
                // There was another one first. It stays useless, also if that one does not come back.
                target.lost.set(target.lost.get() || event == "unavailable");
                if let Detail::InputMethod(input_method) = &mut *target.detail.borrow_mut() {
                    match event {
                        "activate" => input_method.active = true,
                        "deactivate" => input_method.active = false,
                        "done" => input_method.done += 1,
                        _ => {}
                    }
                }
            }
            ("zwp_keyboard_shortcuts_inhibitor_v1", event) => *target.detail.borrow_mut() = Detail::HasShortcuts(event == "active"),
            ("xdg_session_v1", "replaced") => target.lost.set(true),
            (_, "cancelled") => self.forget_source(&target),
            ("wl_data_source", "dnd_finished") => self.drag = None,
            ("ext_idle_notification_v1", event) => *target.detail.borrow_mut() = Detail::Idle(event == "idled"),
            _ => {}
        }

        let mut signature = desc.signature.iter();
        let mut interfaces = desc.arg_interfaces.iter();
        for arg in &mut args {
            let argument = signature.next();
            match arg {
                Arg::Object(id) if *id != 0 => {
                    let known = self.server.get(*id).map(|o| o.client_id.get()).filter(|id| *id != 0);
                    if known.is_none() && argument == Some(&ArgumentType::Object(AllowNull::No)) {
                        return Ok(()); // about something the client does not know anymore
                    }
                    *id = known.unwrap_or(0);
                }
                Arg::NewId(id) => {
                    let interface = desc.child_interface.or(interfaces.next().copied()).ok_or_else(|| context("what?".into()))?;
                    *id = self.server_created(&target, interface, *id);
                }
                _ => {}
            }
        }
        if let Detail::StandIn(source) = &*target.detail.borrow() {
            // The keeper offers this on behalf of the client's own source, which has the same events.
            self.event(source, desc.name, &args);
        } else if target.client_id.get() != 0 {
            self.to_client.write(target.client_id.get(), header.opcode, &args);
        }
        if self.phase == Phase::Sizes {
            self.unsized_shells.retain(|shell| shell.shell(|s| s.serials.is_empty()) == Some(true));
            if self.unsized_shells.is_empty() {
                self.show_contents();
            }
        } else if self.phase == Phase::Live && desc.name == "configure" && target.shell(|s| s.late) == Some(true) {
            self.late_size(&target);
        }
        Ok(())
    }

    /// The events of every picture and every motion of the pointer, passed on as they are: a buffer given back, the
    /// frame callback, presentation feedback, ids that are free again, and the pointer moving, scrolling or clicking
    /// (all but enter and leave). What the rest of `server_event` would do with them, which handles all else (`None`).
    fn frame_event(&mut self, target: &Rc<Object>, opcode: u16, desc: &MessageDesc, body: &[u8]) -> Option<Outcome> {
        let malformed = || Err(format!("{target:?}.{}: {:?}", desc.name, wire::Malformed::Argument));
        let interface = target.interface;
        let client_id = target.client_id.get();
        if std::ptr::eq(interface, WlDisplay::interface()) && desc.name == "delete_id" {
            let Some(id) = wire::word(body, 0) else { return Some(malformed()) };
            if let Some(object) = self.server.remove(id) {
                object.server_id.set(0);
                self.confirm_end(&object);
            }
        } else if std::ptr::eq(interface, WlBuffer::interface()) && desc.name == "release" {
            // After a restart the compositor may release contents the client has back already.
            let was = target.detail.replace(Detail::Buffer { busy: false });
            if !matches!(was, Detail::Buffer { busy: false }) && client_id != 0 {
                self.to_client.write_words(client_id, opcode, &[]);
            }
        } else if std::ptr::eq(interface, WpPresentationFeedback::interface()) && desc.name == "sync_output" {
            let Some(output) = wire::word(body, 0) else { return Some(malformed()) };
            let output = match output {
                0 => 0,
                // Not null: about an output the client does not know anymore, it hears nothing.
                id => match self.server.get(id).map(|o| o.client_id.get()).filter(|id| *id != 0) {
                    Some(id) => id,
                    None => return Some(Ok(())),
                },
            };
            if client_id != 0 {
                self.to_client.write_words(client_id, opcode, &[output]);
            }
        } else {
            // Nothing to remember and nothing to translate but the object. While a restart goes on, the rest of
            // `server_event` sees every event (the keeper's own `wl_display.sync` is a callback too).
            let numbers = |a: &ArgumentType| matches!(a, ArgumentType::Int | ArgumentType::Uint | ArgumentType::Fixed);
            let passed = std::ptr::eq(interface, WlPointer::interface())
                || std::ptr::eq(interface, WlCallback::interface())
                || std::ptr::eq(interface, WpPresentationFeedback::interface());
            let barrier = self.barrier.as_ref().is_some_and(|b| Rc::ptr_eq(b, target));
            if !passed || self.phase != Phase::Live || barrier || !desc.signature.iter().all(numbers) {
                return None;
            }
            let Ok(body) = wire::numbers(desc, body) else { return Some(malformed()) };
            if client_id != 0 {
                self.to_client.write_numbers(client_id, opcode, body);
            }
        }
        Some(Ok(()))
    }

    /// An object made by the compositor in an event of `parent`. Returns its id for the client.
    fn server_created(&mut self, parent: &Rc<Object>, interface: &'static Interface, server_id: u32) -> u32 {
        self.made += 1;
        // The client does not hear of what the keeper's own objects bring.
        let id = if parent.client_id.get() == 0 { 0 } else { self.client.free(server_id) };
        let object = Rc::new(Object::new(interface, parent.version, self.made, self.epoch));
        object.client_id.set(id);
        object.server_id.set(server_id);
        // A buffer from `create` can be made again with `create_immed`.
        if let Detail::Params(create) = &mut *parent.detail.borrow_mut()
            && let Some(args) = create.take()
        {
            let args = std::iter::once(Value::Itself).chain(args).collect();
            *object.creation.borrow_mut() =
                Some(Request { target: parent.clone(), opcode: parent.request("create_immed"), args });
        }
        self.server.remove(server_id);
        self.server.insert(server_id, object.clone());
        if id != 0 {
            self.client.insert(id, object);
        }
        id
    }

    fn global_announced(&mut self, registry: &Rc<Object>, args: &[Arg]) {
        let [Arg::Number(server_name), interface, Arg::Number(version)] = args else { return };
        let Some(interface) = interface.string().and_then(global) else { return };
        // Clients must not use parts of a protocol the keeper does not know either.
        let version = (*version).min(interface.version);
        if self.globals.iter().any(|g| g.server_name == Some(*server_name)) {
            // Another registry of the client already told. After a restart nothing is new in this one either.
            if self.phase == Phase::Globals {
                return;
            }
        } else if let Some(known) =
            self.globals.iter_mut().find(|g| g.server_name.is_none() && !g.removed && g.interface.name == interface.name)
        {
            // The same global of the previous compositor; outputs are matched in their order.
            known.server_name = Some(*server_name);
            known.version = version;
            return;
        } else {
            let taken = |name: u32| self.globals.iter().any(|g| g.name == name);
            let name = if taken(*server_name) { self.globals.iter().map(|g| g.name).max().unwrap_or(0) + 1 } else { *server_name };
            self.globals.push(Global { name, server_name: Some(*server_name), interface, version, removed: false });
        }
        let Some(global) = self.globals.iter().find(|g| g.server_name == Some(*server_name)) else { return };
        let args =
            [Arg::Number(global.name), Arg::Str(Some(interface.name.as_bytes().to_vec())), Arg::Number(global.version)];
        self.event(registry, "global", &args);
    }

    // ---- Messages out ----

    /// Sends the client an event of its object.
    fn event(&mut self, object: &Object, name: &str, args: &[Arg]) {
        if object.client_id.get() != 0 {
            self.to_client.write(object.client_id.get(), object.event(name), args);
        }
    }

    /// Sends the compositor a request, if it knows all objects in it. `itself` is the object it makes.
    fn send(&mut self, target: &Object, opcode: u16, args: &[Value], itself: Option<&Object>) -> bool {
        let mut out = Vec::with_capacity(args.len());
        for value in args {
            out.push(match value {
                Value::Plain(arg) => arg.clone(),
                Value::Object(None) => Arg::Object(0),
                Value::Object(Some(object)) if object.server_id.get() == 0 => return false,
                Value::Object(Some(object)) => Arg::Object(object.server_id.get()),
                Value::Itself => Arg::NewId(itself.map_or(0, |o| o.server_id.get())),
                Value::Global(name) => {
                    let global = self.globals.iter().find(|g| g.name == *name);
                    let usable = global.filter(|g| itself.is_none_or(|o| o.version <= g.version));
                    let Some(name) = usable.and_then(|g| g.server_name) else { return false };
                    Arg::Number(name)
                }
            });
        }
        if target.server_id.get() == 0 {
            return false;
        }
        self.to_server.write(target.server_id.get(), opcode, &out);
        true
    }

    /// Creates an object on the compositor with the request that made it.
    fn create_on_server(&mut self, object: &Rc<Object>, preferred: u32) {
        let creation = object.creation.borrow().clone();
        let id = self.server.free(preferred);
        object.server_id.set(id);
        if creation.is_some_and(|c| self.send(&c.target, c.opcode, &c.args, Some(object))) {
            self.server.insert(id, object.clone());
        } else {
            object.server_id.set(0);
            object.lost.set(true);
        }
    }

    // ---- Restart ----

    /// The compositor is gone and `to_server` now leads to a new one.
    pub fn restart(&mut self) {
        self.epoch += 1;
        self.to_server = Outbox::default();
        self.server = Ids::default();
        self.barrier = None;
        self.leftovers.clear();
        self.selections.extend(self.stand_ins.drain(..).map(|(device, source, _)| (device, source)));
        self.unsized_shells.clear();
        self.any_late = false;
        self.phase = Phase::Globals;
        for global in &mut self.globals {
            global.server_name = None;
        }

        let mut objects: Vec<Rc<Object>> = self.client.iter().cloned().collect();
        objects.sort_by_key(|o| o.order);
        for object in &objects {
            object.server_id.set(0);
        }
        self.display.server_id.set(1);
        self.display.epoch.set(self.epoch);
        self.server.insert(1, self.display.clone());
        // Newest first: a menu closes before the one it was opened from.
        for object in objects.iter().rev() {
            self.part(object);
        }

        let registries: Vec<_> = objects.iter().filter(|o| o.is("wl_registry")).cloned().collect();
        for registry in &registries {
            self.ensure(registry);
        }
        if registries.is_empty() {
            if self.globals.is_empty() {
                // Nothing was bound, so there is nothing to wait for.
                return self.globals_known();
            }
            // The client bound globals and then destroyed its registry (e.g. via wl_fixes): query the new
            // compositor's globals with a registry of our own so its objects can be restored.
            self.own_child(&self.display.clone(), "get_registry", vec![Value::Itself]);
        }
        self.synchronize();
    }

    /// Tells the client what it loses with the old compositor.
    fn part(&mut self, object: &Rc<Object>) {
        if object.ended.get() {
            return self.confirm_end(object);
        }
        if object.lost.get() {
            return;
        }
        if let Some(event) = farewell(object.interface.name) {
            object.lost.set(true);
            let event_desc = &object.interface.events[object.event(event) as usize];
            let args: Vec<Arg> = event_desc.signature.iter().map(|_| Arg::Number(0)).collect();
            self.event(object, event, &args);
            if event_desc.is_destructor {
                self.confirm_end(object);
            }
            if object.is("xdg_popup")
                && let Some(creation) = &*object.creation.borrow()
            {
                // Its surface can become something else, but not this popup again.
                creation.target.lost.set(true);
                if let Some(surface) = creation.target.shell(|s| s.surface.upgrade()).flatten() {
                    surface.surface(|s| *s = Surface::default());
                }
            }
            return;
        }
        if object.is("xdg_toplevel_drag_v1") || object.is("xdg_toplevel_session_v1") {
            object.lost.set(true);
            return;
        }
        if self.drag.take_if(|source| Rc::ptr_eq(source, object)).is_some() {
            self.event(object, "cancelled", &[]);
        }
        let focus = match &mut *object.detail.borrow_mut() {
            Detail::Focus(focus) => focus.take(),
            Detail::Keyboard(keyboard) => keyboard.focus.take(),
            Detail::TextInput(text_input) => {
                text_input.before = text_input.commits;
                text_input.surface.take().map(|surface| (surface, 0))
            }
            Detail::InputMethod(input_method) => {
                let active = std::mem::take(&mut input_method.active);
                input_method.done += u32::from(active);
                input_method.before = input_method.done;
                if !active {
                    return;
                }
                None
            }
            Detail::Idle(active @ true) | Detail::DraggedOver(active @ true) | Detail::HasShortcuts(active @ true) => {
                *active = false;
                None
            }
            Detail::Buffer { busy: true } => None,
            _ => return,
        };
        match (object.interface.name, focus) {
            ("wl_buffer", _) => {
                if !self.is_shown(object) {
                    *object.detail.borrow_mut() = Detail::Buffer { busy: false };
                    self.event(object, "release", &[]);
                }
            }
            ("ext_idle_notification_v1", _) => self.event(object, "resumed", &[]),
            ("wl_data_device", _) => self.event(object, "leave", &[]),
            ("zwp_keyboard_shortcuts_inhibitor_v1", _) => self.event(object, "inactive", &[]),
            ("zwp_input_method_v2", _) => {
                self.event(object, "deactivate", &[]);
                self.event(object, "done", &[]);
            }
            ("zwp_text_input_v3", Some((surface, _))) if surface.client_id.get() != 0 => {
                self.event(object, "leave", &[Arg::Object(surface.client_id.get())]);
            }
            ("zwp_text_input_v3", _) => {}
            ("wl_touch", Some(_)) => self.event(object, "cancel", &[]),
            // A client that destroyed the surface itself does not expect to hear of it again.
            (_, Some((surface, serial))) if surface.client_id.get() != 0 => {
                self.event(object, "leave", &[Arg::Number(serial), Arg::Object(surface.client_id.get())]);
                if object.is("wl_pointer") && object.version >= 5 {
                    self.event(object, "frame", &[]);
                }
            }
            _ => {}
        }
    }

    /// Whether a surface shows this buffer.
    fn is_shown(&self, buffer: &Rc<Object>) -> bool {
        self.client.iter().any(|o| o.surface(|s| s.buffer.as_ref().is_some_and(|b| Rc::ptr_eq(b, buffer))) == Some(true))
    }

    /// Asks the compositor for a sign that it handled everything so far.
    fn synchronize(&mut self) {
        self.barrier = Some(self.own_child(&self.display.clone(), "sync", vec![Value::Itself]));
    }

    /// Makes an object on the new compositor, after everything it needs. `false` if that is impossible.
    fn ensure(&mut self, object: &Rc<Object>) -> bool {
        if object.epoch.get() == self.epoch || object.lost.get() {
            return object.server_id.get() != 0;
        }
        object.epoch.set(self.epoch);
        let Some(creation) = object.creation.borrow().clone() else {
            object.lost.set(true);
            return false;
        };
        object.server_id.set(0);
        if !self.ensure(&creation.target) || !self.ensure_all(&creation.args) {
            object.lost.set(true);
            return false;
        }
        let preferred = Some(object.client_id.get()).filter(|id| (1..SERVER_IDS).contains(id));
        self.create_on_server(object, preferred.unwrap_or(1));
        if object.client_id.get() == 0 {
            self.leftovers.push(object.clone());
        }
        self.repeat(object, false);
        !object.lost.get()
    }

    fn ensure_all(&mut self, args: &[Value]) -> bool {
        args.iter().all(|value| match value {
            Value::Object(Some(object)) => self.ensure(object),
            _ => true,
        })
    }

    /// Sends the requests that make up an object's state.
    fn repeat(&mut self, object: &Rc<Object>, late: bool) {
        let kept: Vec<(u16, Vec<Value>)> =
            object.kept.borrow().iter().filter(|k| k.late == late).map(|k| (k.opcode, k.args.clone())).collect();
        for (opcode, args) in kept {
            if self.ensure_all(&args) {
                self.send(object, opcode, &args, None);
            }
        }
    }

    /// The new compositor's globals are known: make all objects.
    fn globals_known(&mut self) {
        let mut gone = Vec::new();
        for global in self.globals.iter_mut().filter(|g| g.server_name.is_none() && !g.removed) {
            global.removed = true;
            gone.push(global.name);
        }
        let mut objects: Vec<Rc<Object>> = self.client.iter().cloned().collect();
        objects.sort_by_key(|o| o.order);
        for registry in objects.iter().filter(|o| o.is("wl_registry")) {
            for name in &gone {
                self.event(registry, "global_remove", &[Arg::Number(*name)]);
            }
        }
        for object in &objects {
            self.ensure(object);
        }
        for object in &objects {
            self.repeat(object, true);
        }

        // The first commit of a window, without contents, asks for its size.
        self.phase = Phase::Sizes;
        for object in &objects {
            let surface = object.shell(|s| (s.ready).then(|| s.surface.upgrade()).flatten()).flatten();
            object.shell(|s| {
                s.serials.clear();
                s.late = false;
            });
            let Some(surface) = surface.filter(|_| object.server_id.get() != 0) else { continue };
            if surface.surface(|s| s.committed) == Some(true) {
                // Lock screens get their size right away, and must not commit before that.
                if !object.is("ext_session_lock_surface_v1") {
                    self.send(&surface, surface.request("commit"), &[], None);
                }
                self.unsized_shells.push(object.clone());
            }
        }
        if self.unsized_shells.is_empty() {
            self.show_contents();
        }
    }

    /// Stops waiting for the sizes of windows the compositor did not answer for.
    pub fn stop_waiting(&mut self) {
        if self.phase == Phase::Sizes {
            self.unsized_shells.clear();
            self.show_contents();
        }
    }

    /// Windows have their sizes: gives all surfaces their contents and the connection back to the client.
    fn show_contents(&mut self) {
        let mut surfaces: Vec<Rc<Object>> =
            self.client.iter().filter(|o| o.surface(|s| s.committed) == Some(true)).cloned().collect();
        // Parts of a window before the window, so it appears in one piece.
        surfaces.sort_by_key(|s| std::cmp::Reverse(s.depth()));
        for surface in surfaces {
            self.show(&surface);
        }
        for surface in self.client.iter().filter(|o| o.is("wl_surface")).cloned().collect::<Vec<_>>() {
            if waits_for_size(&surface).is_none() {
                self.show_pending(&surface);
            }
        }
        self.offer_selections();
        self.signal_old_points();
        self.drop_leftovers();
        self.phase = Phase::Live;
    }

    /// Gives a surface the contents the client committed last, and answers the last size of its window. A window without
    /// an answer stays as it is until the size comes (see [`Connection::late_size`]).
    fn show(&mut self, surface: &Rc<Object>) {
        let Some((shell, buffer, sync)) = surface.surface(|s| (s.shell.upgrade(), s.buffer.clone(), s.sync.upgrade())) else {
            return;
        };
        if let Some(shell) = shell.filter(|s| !s.ended.get()) {
            let Some(serial) = shell.shell(|s| s.serials.back().copied()).flatten() else {
                // The client got its size from the previous compositor and goes on drawing as if it had one.
                let exists = shell.server_id.get() != 0;
                shell.shell(|s| s.late = s.ready && exists);
                self.any_late |= is_late(&shell);
                return;
            };
            // This answers the earlier sizes too. The client answers them all itself as well, but the compositor
            // forgot them with this answer: hearing about one again would be an error that ends the client.
            shell.shell(|s| {
                s.serials.clear();
                s.late = false;
            });
            self.send(&shell, shell.request("ack_configure"), &[Value::Plain(Arg::Number(serial))], None);
        }
        if let Some(buffer) = buffer.filter(|b| self.ensure(b)) {
            let zero = || Value::Plain(Arg::Number(0));
            let all = || Value::Plain(Arg::Number(i32::MAX as u32));
            self.send(surface, surface.request("attach"), &[Value::Object(Some(buffer)), zero(), zero()], None);
            let damage = if surface.version >= 4 { "damage_buffer" } else { "damage" };
            self.send(surface, surface.request(damage), &[zero(), zero(), all(), all()], None);
            if let Some(sync) = sync.filter(|s| !s.ended.get()) {
                let points = if let Detail::Sync(sync) = &*sync.detail.borrow() { sync.committed.clone() } else { Vec::new() };
                for (opcode, args) in points {
                    if self.ensure_all(&args) {
                        self.send(&sync, opcode, &args, None);
                    }
                }
            }
        }
        self.send(surface, surface.request("commit"), &[], None);
    }

    /// What the client attached or prepared for sync, but did not commit yet.
    fn show_pending(&mut self, surface: &Rc<Object>) {
        if let Some(buffer) = surface.surface(|s| s.pending.clone()).flatten() {
            let zero = || Value::Plain(Arg::Number(0));
            self.send(surface, surface.request("attach"), &[Value::Object(buffer), zero(), zero()], None);
        }
        if let Some(sync) = surface.surface(|s| s.sync.upgrade()).flatten().filter(|s| !s.ended.get()) {
            let points = if let Detail::Sync(sync) = &*sync.detail.borrow() { sync.pending.clone() } else { Vec::new() };
            for (opcode, args) in points {
                if self.ensure_all(&args) {
                    self.send(&sync, opcode, &args, None);
                }
            }
        }
    }

    /// The compositor gives a window its size only after the keeper stopped waiting, while the client has been drawing
    /// it all along: the keeper answers in the client's place, as it would have done before, and shows what the client
    /// drew last. The client's own answer comes too late and is dropped (see [`Shell::acknowledge`]).
    fn late_size(&mut self, shell: &Rc<Object>) {
        let Some(surface) = shell.shell(|s| s.surface.upgrade()).flatten() else { return };
        if waits_for_size(&surface).is_none() {
            return;
        }
        self.show(&surface);
        self.show_pending(&surface);
        self.drop_leftovers();
    }

    /// How many windows, panels and lock screens wait for their size since the keeper stopped waiting for them.
    pub fn late(&self) -> usize {
        self.client.iter().filter(|o| is_late(o)).count()
    }

    /// The old compositor owed the client a signal for every buffer it was done with.
    fn signal_old_points(&mut self) {
        let shown: Vec<(Rc<Object>, u64)> = self
            .client
            .iter()
            .filter_map(|o| o.surface(|s| s.buffer.as_ref().and(s.sync.upgrade())).flatten())
            .filter_map(|sync| {
                let Detail::Sync(sync_points) = &*sync.detail.borrow() else { return None };
                let release = sync.request("set_release_point");
                sync_points.committed.iter().find(|(o, _)| *o == release).and_then(|(_, args)| timeline_point(args))
            })
            .collect();
        for timeline in self.client.iter().filter(|o| o.is("wp_linux_drm_syncobj_timeline_v1")) {
            let Detail::Timeline(point) = *timeline.detail.borrow() else { continue };
            let still_used = shown.iter().any(|(t, p)| Rc::ptr_eq(t, timeline) && *p == point);
            let creation = timeline.creation.borrow();
            let fd = creation.iter().flat_map(|c| &c.args).find_map(|v| match v {
                Value::Plain(Arg::Fd(fd)) => Some(fd.clone()),
                _ => None,
            });
            if let (Some(fd), point @ 1..) = (fd, point - u64::from(still_used)) {
                self.signals.push((fd, point));
            }
        }
    }

    /// Destroys objects that were only made again for others that are done with them.
    fn drop_leftovers(&mut self) {
        let leftovers = std::mem::take(&mut self.leftovers);
        for object in leftovers {
            let Some(destructor) = object.destructor() else { continue };
            if object.is("wl_buffer") && self.is_shown(&object) {
                self.leftovers.push(object);
            } else {
                self.send(&object, destructor, &[], None);
                object.epoch.set(u32::MAX);
            }
        }
    }

    /// Offers what the client had copied again. Doing that the client's way needs the keyboard focus, so the
    /// keeper uses the protocol for clipboard managers and stands in for the client's source.
    fn offer_selections(&mut self) {
        for (device, source) in std::mem::take(&mut self.selections) {
            let Some(seat) = device.creation.borrow().as_ref().and_then(|c| c.args.last().cloned()) else { continue };
            let Some(manager) = global("ext_data_control_manager_v1") else { continue };
            let Some(name) = self.globals.iter().find(|g| g.interface.name == manager.name).map(|g| g.name) else { continue };
            let Some(registry) = self.client.iter().find(|o| o.is("wl_registry")).cloned() else { continue };
            let bind = vec![
                Value::Global(name),
                Value::Plain(Arg::Str(Some(manager.name.as_bytes().to_vec()))),
                Value::Plain(Arg::Number(1)),
                Value::Itself,
            ];
            let manager = self.own(manager, Request { target: registry, opcode: 0, args: bind });
            let own_source = self.own_child(&manager, "create_data_source", vec![Value::Itself]);
            let own_device = self.own_child(&manager, "get_data_device", vec![Value::Itself, seat]);
            let types: Vec<Vec<Value>> =
                source.kept.borrow().iter().filter(|k| k.key.is_none()).map(|k| k.args.clone()).collect();
            for mime in types {
                self.send(&own_source, own_source.request("offer"), &mime, None);
            }
            *own_source.detail.borrow_mut() = Detail::StandIn(source.clone());
            let set = if device.is("wl_data_device") { "set_selection" } else { "set_primary_selection" };
            self.send(&own_device, own_device.request(set), &[Value::Object(Some(own_source.clone()))], None);
            self.send(&own_device, own_device.request("destroy"), &[], None);
            self.send(&manager, manager.request("destroy"), &[], None);
            self.stand_ins.push((device, source, own_source));
        }
    }

    /// Makes an object the client does not know about.
    fn own(&mut self, interface: &'static Interface, creation: Request) -> Rc<Object> {
        let object = Rc::new(Object::new(interface, 1, 0, self.epoch));
        *object.creation.borrow_mut() = Some(creation);
        self.create_on_server(&object, 1);
        object
    }

    fn own_child(&mut self, parent: &Rc<Object>, request: &str, args: Vec<Value>) -> Rc<Object> {
        let opcode = parent.request(request);
        let interface = parent.interface.requests[opcode as usize].child_interface.expect("makes an object");
        self.own(interface, Request { target: parent.clone(), opcode, args })
    }

    /// Whether the client asked for a sign of life and may be doing nothing else until it comes.
    pub fn awaits_answer(&self) -> bool {
        let is_sync = |r: &Request| r.target.is("wl_display");
        self.client.iter().any(|o| o.is("wl_callback") && o.creation.borrow().as_ref().is_some_and(is_sync))
    }

    /// How many windows the client has.
    pub fn windows(&self) -> usize {
        self.client.iter().filter(|o| o.is("xdg_toplevel") && !o.ended.get()).count()
    }
}

impl Default for Connection {
    fn default() -> Connection {
        Connection::new()
    }
}

impl Shell {
    /// The client acknowledged `serial`. Returns whether the compositor should hear about it: not if the serial
    /// came from a previous one, or the keeper answered it (or a later one) already.
    fn acknowledge(&mut self, serial: u32) -> bool {
        let Some(i) = self.serials.iter().position(|s| *s == serial) else { return false };
        self.serials.drain(..=i);
        true
    }
}

fn number(value: &Value) -> Option<u32> {
    if let Value::Plain(arg) = value { arg.number() } else { None }
}

/// Whether the client draws a window, panel or lock screen that the compositor has not given its size since the restart.
fn is_late(shell: &Object) -> bool {
    !shell.ended.get() && shell.shell(|s| s.late && s.ready) == Some(true)
}

/// The window, panel or lock screen of a surface, while what the client shows there waits for its size (see
/// [`Connection::late_size`]).
fn waits_for_size(surface: &Object) -> Option<Rc<Object>> {
    surface.surface(|s| s.shell.upgrade()).flatten().filter(|shell| is_late(shell))
}

fn as_object(value: &Value) -> Option<&Rc<Object>> {
    if let Value::Object(Some(object)) = value { Some(object) } else { None }
}

/// Whether both are the same object, or both none.
fn same(a: Option<&Rc<Object>>, b: Option<&Rc<Object>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// The timeline and point in the arguments of `set_acquire_point` and `set_release_point`.
fn timeline_point(args: &[Value]) -> Option<(Rc<Object>, u64)> {
    let [Value::Object(Some(timeline)), high, low] = args else { return None };
    Some((timeline.clone(), u64::from(number(high)?) << 32 | u64::from(number(low)?)))
}

/// The same with the timeline's file descriptor, to signal the point.
fn timeline_fd(args: &[Value]) -> Option<(Rc<OwnedFd>, u64)> {
    let (timeline, point) = timeline_point(args)?;
    let creation = timeline.creation.borrow();
    let fd = creation.iter().flat_map(|c| &c.args).find_map(|v| if let Value::Plain(Arg::Fd(fd)) = v { Some(fd.clone()) } else { None })?;
    Some((fd, point))
}

/// Whether two files of a compositor, like keymaps, begin with the same `size` bytes. `false` where one cannot be read.
fn same_contents(a: &OwnedFd, b: &OwnedFd, size: u32) -> bool {
    // Keymaps are 50 to 100 KB.
    let Some(size) = usize::try_from(size).ok().filter(|size| *size <= 4 << 20) else { return false };
    let read = |file: &OwnedFd| {
        let mut text = vec![0; size];
        let mut done = 0;
        while done < size {
            // At an offset: the file's own position stays where the client expects it.
            match rustix::io::retry_on_intr(|| rustix::io::pread(file, &mut text[done..], done as u64)) {
                Ok(0) | Err(_) => return None,
                Ok(read) => done += read,
            }
        }
        Some(text)
    };
    read(a).is_some_and(|a| read(b).is_some_and(|b| a == b))
}

#[cfg(test)]
mod tests;
