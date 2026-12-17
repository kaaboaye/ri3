//! Window icons in titlebars (`title_window_icon`). Looking one up reads desktop files and icon themes, which
//! can take tens of milliseconds, so a worker thread does it; until the icon is there, the title is drawn
//! without it. The thread starts with the first icon that is needed.

use std::collections::HashMap;
use std::sync::mpsc;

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
}

impl Icons {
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
                let size = (image.size as i32, image.size as i32);
                let buffer = MemoryRenderBuffer::from_slice(&image.bgra, Fourcc::Argb8888, size, 1, Transform::Normal, None);
                state.icons.cache.insert(key, Some(TextBuffer { buffer, size }));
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
