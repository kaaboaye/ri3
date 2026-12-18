//! Window icons in titlebars (`title_window_icon`). Looking one up reads desktop files and icon themes, which
//! can take tens of milliseconds, so a worker thread does it; until the icon is there, the title is drawn
//! without it. The thread starts with the first icon that is needed.

use std::collections::HashMap;
use std::sync::mpsc;

use ri3_tree::WindowId;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{self, Event};
use smithay::utils::Transform;

use crate::state::Ri3;
use crate::text::TextBuffer;

/// An application (Wayland app id or X11 class) and a size in pixels.
type Key = (String, u32);

#[derive(Default)]
pub struct Icons {
    worker: Option<mpsc::Sender<Key>>,
    /// Finished lookups; `None` while one is running and for applications without an icon.
    cache: HashMap<Key, Option<TextBuffer>>,
    /// How many lookups are running.
    running: usize,
    /// Raw `_NET_WM_ICON` properties of X11 windows, kept so icons re-scale cleanly on scale/font changes.
    window_icons: HashMap<WindowId, Vec<u32>>,
    /// Decoded per-window `_NET_WM_ICON` buffers, keyed by `(window, pixel size)`.
    window_cache: HashMap<(WindowId, u32), Option<TextBuffer>>,
}

fn buffer_of(image: ri3_icons::Image) -> TextBuffer {
    let size = (image.size as i32, image.size as i32);
    let buffer = MemoryRenderBuffer::from_slice(&image.bgra, Fourcc::Argb8888, size, 1, Transform::Normal, None);
    TextBuffer { buffer, size }
}

impl Icons {
    /// Stores or clears an X11 window's `_NET_WM_ICON` data.
    pub fn set_window_icon(&mut self, window: WindowId, data: Vec<u32>) {
        self.window_cache.retain(|(id, _), _| *id != window);
        if data.is_empty() {
            self.window_icons.remove(&window);
        } else {
            self.window_icons.insert(window, data);
        }
    }

    /// Drops cached icons for a closed window.
    pub fn forget_window(&mut self, window: WindowId) {
        self.window_icons.remove(&window);
        self.window_cache.retain(|(id, _), _| *id != window);
    }

    /// Icon for a titlebar: prefers the window's own `_NET_WM_ICON`, falling back to `.desktop` / icon theme lookup.
    pub fn get_for(&mut self, window: Option<WindowId>, app: Option<&str>, size: u32) -> Option<TextBuffer> {
        if size == 0 {
            return None;
        }
        if let Some(id) = window
            && self.window_icons.contains_key(&id)
        {
            if let Some(cached) = self.window_cache.get(&(id, size)) {
                if cached.is_some() {
                    return cached.clone();
                }
            } else {
                let decoded = self
                    .window_icons
                    .get(&id)
                    .and_then(|data| ri3_icons::Image::from_net_wm_icon(data, size))
                    .map(buffer_of);
                self.window_cache.insert((id, size), decoded.clone());
                if decoded.is_some() {
                    return decoded;
                }
            }
        }
        app.and_then(|app| self.get(app, size))
    }

    /// The icon of `app`, if it is loaded. Asks for it the first time.
    pub fn get(&mut self, app: &str, size: u32) -> Option<TextBuffer> {
        let key = (app.to_string(), size);
        if let Some(icon) = self.cache.get(&key) {
            return icon.clone();
        }
        if let Some(worker) = &self.worker {
            self.running += usize::from(worker.send(key.clone()).is_ok());
            self.cache.insert(key, None);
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
        let (requests, jobs) = mpsc::channel::<Key>();
        let (results, done) = channel::channel::<(Key, Option<ri3_icons::Image>)>();
        let inserted = loop_handle.insert_source(done, |event, _, state| {
            let Event::Msg((key, image)) = event else { return };
            state.icons.running = state.icons.running.saturating_sub(1);
            if let Some(image) = image {
                state.icons.cache.insert(key, Some(buffer_of(image)));
                state.needs_redraw = true;
            }
        });
        let worker = std::thread::Builder::new().name("ri3-icons".into()).spawn(move || {
            let mut icons = ri3_icons::Icons::new(ri3_icons::gtk_icon_theme().as_deref());
            for (app, size) in jobs {
                let image = icons.for_app(&app, size);
                if results.send(((app, size), image)).is_err() {
                    return;
                }
            }
        });
        match (inserted, worker) {
            (Ok(_), Ok(_)) => self.worker = Some(requests),
            _ => tracing::warn!("no window icons: could not start the icon thread"),
        }
    }
}
