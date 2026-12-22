//! Window icons in titlebars (`title_window_icon`). Looking one up reads desktop files, icon themes, or an X11
//! window's `_NET_WM_ICON` property, so a worker thread does it without blocking the compositor; until the icon is
//! there, the title is drawn without it. The thread starts with the first icon that is needed.

use std::collections::HashMap;
use std::sync::mpsc;

use ri3_keeper::x11::{Impatient, connect as connect_x11};
use ri3_tree::WindowId;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{self, Event};
use smithay::reexports::x11rb::errors::ReplyError;
use smithay::reexports::x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _};
use smithay::reexports::x11rb::rust_connection::RustConnection;
use smithay::utils::Transform;

use crate::state::Ri3;
use crate::text::TextBuffer;

/// An application (Wayland app id or X11 class) and a size in pixels.
type Key = (String, u32);

/// Cap on `_NET_WM_ICON` reads (4 MiB of 32-bit values).
const MAX_ICON_LONGS: u32 = 1024 * 1024;

enum Job {
    App {
        app: String,
        size: u32,
    },
    X11 {
        window: WindowId,
        x11_id: u32,
        display: u32,
        x11_gen: u64,
        size: u32,
        generation: u64,
        has_app: bool,
    },
    DisconnectX11,
}

enum Reply {
    App {
        key: Key,
        image: Option<ri3_icons::Image>,
    },
    X11 {
        window: WindowId,
        size: u32,
        generation: u64,
        has_app: bool,
        image: Option<ri3_icons::Image>,
    },
}

enum WindowIconState {
    Pending,
    Refreshing(TextBuffer),
    Missing,
    Ready(TextBuffer),
}

struct WindowIcon {
    generation: u64,
    stale: bool,
    state: WindowIconState,
}

#[derive(Default)]
pub struct Icons {
    worker: Option<mpsc::Sender<Job>>,
    /// Finished lookups; `None` while one is running and for applications without an icon.
    cache: Vec<(String, u32, Option<TextBuffer>)>,
    /// How many lookups are running.
    running: usize,
    /// Active X11 display and connection generation for background `_NET_WM_ICON` reads.
    x11: Option<(u32, u64)>,
    /// Monotonic counter tagging each X11 icon fetch so stale replies are ignored.
    next_generation: u64,
    /// Decoded per-window `_NET_WM_ICON` buffer for the requested pixel size (never the raw property).
    window_cache: HashMap<(WindowId, u32), WindowIcon>,
    /// Incremented whenever a cached icon is loaded, changed, or invalidated, so titlebar caches know to rebuild.
    generation: u64,
}

fn buffer_of(image: ri3_icons::Image) -> TextBuffer {
    let size = (image.size as i32, image.size as i32);
    let buffer = MemoryRenderBuffer::from_slice(&image.bgra, Fourcc::Argb8888, size, 1, Transform::Normal, None);
    TextBuffer { buffer, size }
}

struct WorkerX11 {
    display: u32,
    x11_gen: u64,
    conn: RustConnection<Impatient>,
    net_wm_icon: Atom,
}

impl WorkerX11 {
    fn connect(display: u32, x11_gen: u64) -> Option<Self> {
        let _asking = ri3_keeper::x11::asking("a connection for the titlebars' icons");
        let conn = connect_x11(display).ok()?;
        let net_wm_icon = conn.intern_atom(false, b"_NET_WM_ICON").ok()?.reply().ok()?.atom;
        Some(Self { display, x11_gen, conn, net_wm_icon })
    }

    /// Reads `_NET_WM_ICON` for `x11_id`, decodes only `size`, and drops the raw property immediately.
    /// Returns `Err(())` if the X11 connection itself broke.
    fn fetch(&self, x11_id: u32, size: u32) -> Result<Option<ri3_icons::Image>, ()> {
        let _asking = ri3_keeper::x11::asking("a window's _NET_WM_ICON");
        let cookie = self
            .conn
            .get_property(false, x11_id, self.net_wm_icon, AtomEnum::CARDINAL, 0, MAX_ICON_LONGS)
            .map_err(|_| ())?;
        match cookie.reply() {
            Ok(reply) => {
                if reply.format != 32 || reply.type_ != u32::from(AtomEnum::CARDINAL) {
                    return Ok(None);
                }
                let raw: Vec<u32> = reply.value32().map(|v| v.collect()).unwrap_or_default();
                Ok(ri3_icons::Image::from_net_wm_icon(&raw, size))
            }
            Err(ReplyError::X11Error(_)) => Ok(None),
            Err(ReplyError::ConnectionError(_)) => Err(()),
        }
    }
}

impl Icons {
    /// Monotonic counter incremented whenever cached icons change.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Updates the X11 display the worker connects to for lazy `_NET_WM_ICON` fetches.
    pub fn set_x11_display(&mut self, display: Option<(u32, u64)>) {
        if self.x11 != display {
            self.generation = self.generation.wrapping_add(1);
        }
        self.x11 = display;
        if display.is_none()
            && let Some(worker) = &self.worker
        {
            let _ = worker.send(Job::DisconnectX11);
        }
    }

    /// Marks any cached `_NET_WM_ICON` for `window` stale so it is re-fetched only if drawn again.
    pub fn invalidate_window(&mut self, window: WindowId) {
        let mut changed = false;
        self.window_cache.retain(|&(id, _), entry| {
            if id != window {
                return true;
            }
            changed = true;
            match entry.state {
                WindowIconState::Missing => false,
                WindowIconState::Pending | WindowIconState::Refreshing(_) | WindowIconState::Ready(_) => {
                    entry.stale = true;
                    true
                }
            }
        });
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Drops cached icons for a closed window.
    pub fn forget_window(&mut self, window: WindowId) {
        let before = self.window_cache.len();
        self.window_cache.retain(|&(id, _), _| id != window);
        if self.window_cache.len() != before {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Icon for a titlebar: prefers the window's own `_NET_WM_ICON`, falling back to `.desktop` / icon theme lookup.
    pub fn get_for(
        &mut self,
        window: Option<WindowId>,
        x11_id: Option<u32>,
        app: Option<&str>,
        size: u32,
    ) -> Option<TextBuffer> {
        if size == 0 {
            return None;
        }
        if let (Some(id), Some(x11_id), Some((display, x11_gen))) = (window, x11_id, self.x11) {
            let key = (id, size);
            let existing_buffer = match self.window_cache.get(&key) {
                Some(entry) if !entry.stale => match &entry.state {
                    WindowIconState::Ready(buf) | WindowIconState::Refreshing(buf) => return Some(buf.clone()),
                    WindowIconState::Pending => return None,
                    WindowIconState::Missing => return app.and_then(|app| self.get(app, size)),
                },
                Some(entry) => match &entry.state {
                    WindowIconState::Ready(buf) | WindowIconState::Refreshing(buf) => Some(buf.clone()),
                    WindowIconState::Pending | WindowIconState::Missing => None,
                },
                None => None,
            };
            if let Some(worker) = &self.worker {
                self.next_generation = self.next_generation.wrapping_add(1);
                let generation = self.next_generation;
                let job = Job::X11 {
                    window: id,
                    x11_id,
                    display,
                    x11_gen,
                    size,
                    generation,
                    has_app: app.is_some(),
                };
                if worker.send(job).is_ok() {
                    self.running += 1;
                    let state = match &existing_buffer {
                        Some(buf) => WindowIconState::Refreshing(buf.clone()),
                        None => WindowIconState::Pending,
                    };
                    self.window_cache.insert(key, WindowIcon { generation, stale: false, state });
                }
            }
            return existing_buffer;
        }
        app.and_then(|app| self.get(app, size))
    }

    /// The icon of `app`, if it is loaded. Asks for it the first time.
    pub fn get(&mut self, app: &str, size: u32) -> Option<TextBuffer> {
        if let Some((_, _, icon)) = self.cache.iter().find(|(a, s, _)| *s == size && a == app) {
            return icon.clone();
        }
        if let Some(worker) = &self.worker {
            let job = Job::App { app: app.to_string(), size };
            self.running += usize::from(worker.send(job).is_ok());
            self.cache.push((app.to_string(), size, None));
        }
        None
    }

    pub fn are_loading(&self) -> bool {
        self.running > 0
    }

    /// Starts the worker thread, if it is not running yet.
    pub fn start(&mut self, loop_handle: &LoopHandle<'static, Ri3>) {
        if self.worker.is_some() {
            return;
        }
        let (requests, jobs) = mpsc::channel::<Job>();
        let (results, done) = channel::channel::<Reply>();
        let inserted = loop_handle.insert_source(done, |event, _, state| {
            let Event::Msg(reply) = event else { return };
            state.icons.running = state.icons.running.saturating_sub(1);
            match reply {
                Reply::App { key, image } => {
                    if let Some(image) = image {
                        let icon = Some(buffer_of(image));
                        match state.icons.cache.iter_mut().find(|(a, s, _)| *s == key.1 && *a == key.0) {
                            Some(slot) => slot.2 = icon,
                            None => state.icons.cache.push((key.0, key.1, icon)),
                        }
                        state.icons.generation = state.icons.generation.wrapping_add(1);
                        state.needs_redraw = true;
                    }
                }
                Reply::X11 { window, size, generation, has_app, image } => {
                    let Some(entry) = state.icons.window_cache.get_mut(&(window, size)) else { return };
                    if entry.generation != generation {
                        return;
                    }
                    let had_icon = matches!(entry.state, WindowIconState::Refreshing(_));
                    match image {
                        Some(image) => {
                            entry.state = WindowIconState::Ready(buffer_of(image));
                            state.icons.generation = state.icons.generation.wrapping_add(1);
                            state.needs_redraw = true;
                        }
                        None => {
                            entry.state = WindowIconState::Missing;
                            if had_icon || has_app {
                                state.icons.generation = state.icons.generation.wrapping_add(1);
                                state.needs_redraw = true;
                            }
                        }
                    }
                }
            }
        });
        let worker = std::thread::Builder::new().name("ri3-icons".into()).spawn(move || {
            let mut icons = ri3_icons::Icons::new(ri3_icons::gtk_icon_theme().as_deref());
            let mut x11: Option<WorkerX11> = None;
            for job in jobs {
                match job {
                    Job::App { app, size } => {
                        let image = icons.for_app(&app, size);
                        if results.send(Reply::App { key: (app, size), image }).is_err() {
                            return;
                        }
                    }
                    Job::X11 { window, x11_id, display, x11_gen, size, generation, has_app } => {
                        if x11.as_ref().is_none_or(|c| c.display != display || c.x11_gen != x11_gen) {
                            x11 = WorkerX11::connect(display, x11_gen);
                        }
                        let image = match x11.as_ref() {
                            Some(conn) => match conn.fetch(x11_id, size) {
                                Ok(img) => img,
                                Err(()) => {
                                    x11 = None;
                                    None
                                }
                            },
                            None => None,
                        };
                        if results.send(Reply::X11 { window, size, generation, has_app, image }).is_err() {
                            return;
                        }
                    }
                    Job::DisconnectX11 => {
                        x11 = None;
                    }
                }
            }
        });
        match (inserted, worker) {
            (Ok(_), Ok(_)) => self.worker = Some(requests),
            _ => tracing::warn!("no window icons: could not start the icon thread"),
        }
    }
}

impl Ri3 {
    /// Asks for the icons of all titlebars and tabs now, while the apps come back after a restart: the first picture
    /// waits for them (see `crate::handover`), and would otherwise only ask for them once every window is back.
    pub fn load_title_icons(&mut self) {
        let layout = self.layouts.current();
        for shown in &layout.outputs {
            let Some(output) = self.space.outputs().find(|o| crate::outputs::output_name(o) == shown.name) else { continue };
            let scale = output.current_scale().fractional_scale();
            for item in &shown.items {
                let ri3_tree::snapshot::Item::Title(title) = item else { continue };
                if let Some((icon, pixels)) = crate::render::title_icon(title, scale) {
                    let _ = self.icons.get_for(icon.window, icon.x11_id, icon.app.as_deref(), pixels);
                }
            }
        }
    }
}
