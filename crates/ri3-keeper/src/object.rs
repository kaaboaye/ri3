//! A client's protocol objects, with everything needed to create them again on another compositor.
//!
//! Objects refer to each other through `Rc`: a buffer keeps its pool, a surface its current buffer, also after
//! the client destroyed them, for as long as something that still exists needs them to be created.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

use wayland_client::backend::protocol::Interface;

use crate::wire::Arg;

/// Ids from here on are handed out by the compositor.
pub const SERVER_IDS: u32 = 0xff00_0000;

pub struct Object {
    pub interface: &'static Interface,
    pub version: u32,
    /// Objects are numbered in the order the client made them.
    pub order: u64,
    /// The id the client knows it by; 0 once the client forgot it.
    pub client_id: Cell<u32>,
    /// The id on the compositor; 0 if it does not exist there.
    pub server_id: Cell<u32>,
    /// The compositor `server_id` is for (they are counted).
    pub epoch: Cell<u32>,
    /// The client destroyed it; its id is free once the compositor confirmed that.
    pub ended: Cell<bool>,
    /// It did not survive a restart: whatever the client says to it is dropped.
    pub lost: Cell<bool>,
    /// The request that made it. Objects made by the compositor have none.
    pub creation: RefCell<Option<Request>>,
    /// Requests that make up its state, see [`crate::protocols::keep`].
    pub kept: RefCell<Vec<Kept>>,
    pub detail: RefCell<Detail>,
}

/// A request as remembered: objects by reference, not by their id of the moment.
#[derive(Clone)]
pub struct Request {
    pub target: Rc<Object>,
    pub opcode: u16,
    pub args: Vec<Value>,
}

#[derive(Clone)]
pub enum Value {
    Plain(Arg),
    Object(Option<Rc<Object>>),
    /// The object this request makes.
    Itself,
    /// The name of a global, as the client knows it.
    Global(u32),
}

pub struct Kept {
    /// A later request with the same key replaces this one; `None` for those that all count.
    pub key: Option<&'static str>,
    pub late: bool,
    pub opcode: u16,
    pub args: Vec<Value>,
}

/// What has to be followed for some interfaces.
#[derive(Default)]
pub enum Detail {
    #[default]
    None,
    Surface(Surface),
    Shell(Shell),
    Buffer {
        /// The client is waiting for the compositor to release it.
        busy: bool,
    },
    /// A pointer or touch device: the surface that has it, and since which serial.
    Focus(Option<(Rc<Object>, u32)>),
    /// `wl_keyboard`.
    Keyboard(Keyboard),
    /// `wl_data_device`: something is being dragged over the client.
    DraggedOver(bool),
    /// `zwp_keyboard_shortcuts_inhibitor_v1`: the client gets all keys while it has the focus.
    HasShortcuts(bool),
    TextInput(TextInput),
    InputMethod(InputMethod),
    /// `zwp_linux_buffer_params_v1`: the arguments of `create`, until the buffer arrives.
    Params(Option<Vec<Value>>),
    /// `wp_linux_drm_syncobj_surface_v1`: double-buffered acquire/release point requests.
    Sync(SyncPoints),
    /// `ext_idle_notification_v1`: the client was told the user is idle.
    Idle(bool),
    /// A source of the keeper's own, offering what this one of the client's has.
    StandIn(Rc<Object>),
    /// `wp_linux_drm_syncobj_timeline_v1`: the last point the compositor was asked to signal.
    Timeline(u64),
    /// `wp_security_context_v1`, which only the keeper knows, until it is committed.
    Sandbox(Option<SandboxListener>),
}

/// A sandbox's socket, which the keeper listens on itself: apps that connect there are clients like others, which ri3 is
/// told are sandboxed. It stops when the other end of `close` is closed.
pub struct SandboxListener {
    pub listen: Rc<std::os::fd::OwnedFd>,
    pub close: Rc<std::os::fd::OwnedFd>,
    pub sandbox: crate::control::Sandbox,
}

#[derive(Default)]
pub struct Surface {
    pub committed: bool,
    /// Attached, but not committed yet.
    pub pending: Option<Option<Rc<Object>>>,
    pub buffer: Option<Rc<Object>>,
    /// The object that makes it a window, panel or lock screen.
    pub shell: Weak<Object>,
    /// Its explicit sync object.
    pub sync: Weak<Object>,
    /// As a subsurface: what it belongs to.
    pub parent: Weak<Object>,
}

/// `wp_linux_drm_syncobj_surface_v1`: acquire and release points are double-buffered on the surface.
#[derive(Default)]
pub struct SyncPoints {
    /// Set since the last commit, not yet committed.
    pub pending: Vec<(u16, Vec<Value>)>,
    /// Committed with the surface's current buffer.
    pub committed: Vec<(u16, Vec<Value>)>,
}

/// `wl_keyboard`: the surface that has it, and since which serial, and the keymap the client has.
#[derive(Default)]
pub struct Keyboard {
    pub focus: Option<(Rc<Object>, u32)>,
    pub keymap: Option<Keymap>,
}

/// What `wl_keyboard.keymap` said last. The next compositor sends the same keymap again, which the client is not told.
pub struct Keymap {
    pub format: u32,
    pub file: Rc<std::os::fd::OwnedFd>,
    pub size: u32,
    /// The compositor's, see `Connection::epoch`.
    pub epoch: u32,
}

/// `zwp_text_input_v3`. The compositor names the number of commits it has seen, which the client compares with its own.
#[derive(Default)]
pub struct TextInput {
    /// The surface the client was told has the text field.
    pub surface: Option<Rc<Object>>,
    pub commits: u32,
    /// How many of them the previous compositors got.
    pub before: u32,
}

/// `zwp_input_method_v2`. Here it is the client that names the number of `done` events.
#[derive(Default)]
pub struct InputMethod {
    pub active: bool,
    pub done: u32,
    /// How many of them did not come from this compositor.
    pub before: u32,
}

/// An object that gives a surface its size with `configure` events the client has to acknowledge.
#[derive(Default)]
pub struct Shell {
    pub surface: Weak<Object>,
    /// The role is complete, so a commit brings a `configure`.
    pub ready: bool,
    /// Serials the client has not acknowledged yet, and the keeper has not on the client's behalf.
    pub serials: VecDeque<u32>,
    /// The compositor gave it no size after a restart before the keeper stopped waiting, while the client has had one all
    /// along: what the client shows waits for that size (see `Connection::late_size`).
    pub late: bool,
}

impl Object {
    /// An object without ids yet.
    pub fn new(interface: &'static Interface, version: u32, order: u64, epoch: u32) -> Object {
        let detail = match interface.name {
            "wl_surface" => Detail::Surface(Surface::default()),
            "xdg_surface" | "zwlr_layer_surface_v1" | "ext_session_lock_surface_v1" => Detail::Shell(Shell::default()),
            "wl_buffer" => Detail::Buffer { busy: false },
            "wl_pointer" | "wl_touch" => Detail::Focus(None),
            "wl_keyboard" => Detail::Keyboard(Keyboard::default()),
            "wl_data_device" => Detail::DraggedOver(false),
            "zwp_keyboard_shortcuts_inhibitor_v1" => Detail::HasShortcuts(false),
            "zwp_text_input_v3" => Detail::TextInput(TextInput::default()),
            "zwp_input_method_v2" => Detail::InputMethod(InputMethod::default()),
            "zwp_linux_buffer_params_v1" => Detail::Params(None),
            "wp_linux_drm_syncobj_surface_v1" => Detail::Sync(SyncPoints::default()),
            "wp_linux_drm_syncobj_timeline_v1" => Detail::Timeline(0),
            "ext_idle_notification_v1" => Detail::Idle(false),
            _ => Detail::None,
        };
        Object {
            interface,
            version,
            order,
            client_id: Cell::new(0),
            server_id: Cell::new(0),
            epoch: Cell::new(epoch),
            ended: Cell::new(false),
            lost: Cell::new(false),
            creation: RefCell::default(),
            kept: RefCell::default(),
            detail: RefCell::new(detail),
        }
    }

    pub fn is(&self, interface: &str) -> bool {
        self.interface.name == interface
    }

    /// The opcode of a request without arguments that destroys the object.
    pub fn destructor(&self) -> Option<u16> {
        let requests = self.interface.requests.iter();
        requests.clone().position(|r| r.is_destructor && r.signature.is_empty()).map(|i| i as u16)
    }

    pub fn request(&self, name: &str) -> u16 {
        let position = self.interface.requests.iter().position(|r| r.name == name);
        position.unwrap_or_else(|| panic!("{} has no request {name}", self.interface.name)) as u16
    }

    pub fn event(&self, name: &str) -> u16 {
        let position = self.interface.events.iter().position(|e| e.name == name);
        position.unwrap_or_else(|| panic!("{} has no event {name}", self.interface.name)) as u16
    }

    /// Changes the surface's details, if it is one.
    pub fn surface<T>(&self, change: impl FnOnce(&mut Surface) -> T) -> Option<T> {
        match &mut *self.detail.borrow_mut() {
            Detail::Surface(surface) => Some(change(surface)),
            _ => None,
        }
    }

    pub fn shell<T>(&self, change: impl FnOnce(&mut Shell) -> T) -> Option<T> {
        match &mut *self.detail.borrow_mut() {
            Detail::Shell(shell) => Some(change(shell)),
            _ => None,
        }
    }

    /// How many surfaces this one is nested in.
    pub fn depth(&self) -> usize {
        let parent = self.surface(|s| s.parent.upgrade()).flatten();
        parent.map_or(0, |parent| 1 + parent.depth())
    }
}

impl std::fmt::Debug for Object {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}#{}", self.interface.name, self.client_id.get())
    }
}

/// The objects of one side of a connection by id.
#[derive(Default)]
pub struct Ids {
    /// Ids the client hands out, from 1.
    low: Vec<Option<Rc<Object>>>,
    /// Ids the compositor hands out, from [`SERVER_IDS`].
    high: Vec<Option<Rc<Object>>>,
}

impl Ids {
    fn slot(&mut self, id: u32) -> (&mut Vec<Option<Rc<Object>>>, usize) {
        if id >= SERVER_IDS {
            (&mut self.high, (id - SERVER_IDS) as usize)
        } else {
            (&mut self.low, (id as usize).wrapping_sub(1))
        }
    }

    pub fn get(&self, id: u32) -> Option<&Rc<Object>> {
        let (ids, i) = if id >= SERVER_IDS {
            (&self.high, (id - SERVER_IDS) as usize)
        } else {
            (&self.low, (id as usize).checked_sub(1)?)
        };
        ids.get(i)?.as_ref()
    }

    /// Puts an object at a free id. Ids are handed out without gaps: `false` if this one leaves one, or is taken.
    pub fn insert(&mut self, id: u32, object: Rc<Object>) -> bool {
        let (ids, i) = self.slot(id);
        if i == ids.len() {
            ids.push(None);
        }
        match ids.get_mut(i) {
            Some(slot @ None) => {
                *slot = Some(object);
                true
            }
            _ => false,
        }
    }

    pub fn remove(&mut self, id: u32) -> Option<Rc<Object>> {
        let (ids, i) = self.slot(id);
        ids.get_mut(i)?.take()
    }

    /// A free id in the same range as `preferred`, that one if possible.
    pub fn free(&mut self, preferred: u32) -> u32 {
        let first = if preferred >= SERVER_IDS { SERVER_IDS } else { 1 };
        let (ids, i) = self.slot(preferred);
        let is_free = |slot: Option<&Option<Rc<Object>>>| slot.is_some_and(Option::is_none);
        if i == ids.len() || is_free(ids.get(i)) {
            return preferred;
        }
        first + ids.iter().position(Option::is_none).unwrap_or(ids.len()) as u32
    }

    pub fn iter(&self) -> impl Iterator<Item = &Rc<Object>> {
        self.low.iter().chain(&self.high).flatten()
    }
}
