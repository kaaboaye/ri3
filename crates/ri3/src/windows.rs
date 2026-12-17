//! Bridges windows (Wayland toplevels and X11 windows) and the i3 tree: managing new windows, applying layout
//! results, keyboard focus.

use std::collections::HashMap;

use ri3_tree::{ConId, Owner, Rect, WindowId, WindowInfo};
use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::with_states;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData};
use smithay::xwayland::X11Surface;

use crate::focus::KeyboardFocusTarget;
use crate::state::Ri3;

/// The tree's id for a window, stored in the smithay `Window`'s user data.
struct WindowIdData(WindowId);

#[derive(Default)]
pub struct Windows {
    by_id: HashMap<WindowId, Window>,
    next_id: u64,
    /// Toplevels created but not yet managed (they have not done their initial commit).
    pending: Vec<Window>,
    /// Override-redirect X11 windows (menus, tooltips), bottom to top: not in the tree, drawn above everything
    /// at their own position.
    pub unmanaged: Vec<Window>,
    /// What has keyboard focus, to avoid re-sending focus.
    pub keyboard_focus: Option<KeyboardFocusTarget>,
}

impl Windows {
    pub fn get(&self, id: WindowId) -> Option<&Window> {
        self.by_id.get(&id)
    }

    pub fn id_of(window: &Window) -> Option<WindowId> {
        window.user_data().get::<WindowIdData>().map(|d| d.0)
    }

    /// The managed or pending window whose (root) surface is `surface`, Wayland or X11.
    pub fn find_by_surface(&self, surface: &WlSurface) -> Option<Window> {
        self.by_id.values().chain(self.pending.iter()).find(|w| w.wl_surface().is_some_and(|s| *s == *surface)).cloned()
    }

    /// The managed window of an X11 surface.
    pub fn find_x11(&self, surface: &X11Surface) -> Option<Window> {
        self.by_id.values().find(|w| w.x11_surface() == Some(surface)).cloned()
    }

    pub fn all(&self) -> impl Iterator<Item = &Window> {
        self.by_id.values()
    }
}

fn toplevel_info(toplevel: &ToplevelSurface) -> WindowInfo {
    let (title, app_id, parent) = with_states(toplevel.wl_surface(), |states| {
        let data = states.data_map.get::<XdgToplevelSurfaceData>().unwrap().lock().unwrap();
        (data.title.clone(), data.app_id.clone(), data.parent.clone())
    });
    let (min, max) = with_states(toplevel.wl_surface(), |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        (current.min_size, current.max_size)
    });
    let size = |s: smithay::utils::Size<i32, smithay::utils::Logical>| (s.w > 0 || s.h > 0).then_some((s.w, s.h));
    WindowInfo {
        class: app_id.clone(),
        instance: app_id,
        title,
        // A toplevel with a parent is a dialog; `transient_for` is resolved by the caller.
        window_type: Some(if parent.is_some() { "dialog" } else { "normal" }.into()),
        min_size: size(min),
        max_size: size(max),
        ..Default::default()
    }
}

impl Ri3 {
    /// Registers a new toplevel; it is managed on its initial commit, when its app id and title are known.
    pub fn add_toplevel(&mut self, window: Window) {
        tracing::debug!("new toplevel");
        self.windows.pending.push(window);
    }

    /// Called on every toplevel commit: manages it the first time.
    pub fn manage_if_pending(&mut self, surface: &WlSurface) {
        let Some(pos) = self.windows.pending.iter().position(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
        else {
            return;
        };
        let window = self.windows.pending.remove(pos);
        let toplevel = window.toplevel().unwrap().clone();

        let mut info = toplevel_info(&toplevel);
        let parent = with_states(toplevel.wl_surface(), |states| {
            states.data_map.get::<XdgToplevelSurfaceData>().unwrap().lock().unwrap().parent.clone()
        });
        info.transient_for = parent.and_then(|p| self.windows.find_by_surface(&p)).and_then(|w| Windows::id_of(&w));
        self.manage_window(window, info);
    }

    /// Puts a new window (Wayland or X11) into the tree and lays it out.
    pub fn manage_window(&mut self, window: Window, mut info: WindowInfo) -> ConId {
        self.windows.next_id += 1;
        let id = WindowId(self.windows.next_id);
        window.user_data().insert_if_missing(|| WindowIdData(id));
        self.windows.by_id.insert(id, window);

        info.id = Some(id);
        info.owner = Owner::User;
        let con = self.tree.manage(info);
        tracing::debug!(?id, ?con, "managed window");
        self.apply_layout();
        con
    }

    pub fn remove_toplevel(&mut self, surface: &ToplevelSurface) {
        self.windows.pending.retain(|w| w.toplevel().is_none_or(|t| t != surface));
        let Some(window) = self.windows.find_by_surface(surface.wl_surface()) else { return };
        self.unmanage(&window);
    }

    /// Takes a closed window out of the tree.
    pub fn unmanage(&mut self, window: &Window) {
        let Some(id) = Windows::id_of(window) else { return };
        if self.windows.by_id.remove(&id).is_none() {
            return;
        }
        self.space.unmap_elem(window);
        if let Some(con) = self.tree.find_window(id) {
            self.tree.close(con);
        }
        self.apply_layout();
    }

    pub fn update_toplevel_info(&mut self, surface: &ToplevelSurface) {
        let Some(window) = self.windows.find_by_surface(surface.wl_surface()) else { return };
        let Some(con) = Windows::id_of(&window).and_then(|id| self.tree.find_window(id)) else { return };
        let fresh = toplevel_info(surface);
        self.tree.update_window(con, |w| {
            w.title = fresh.title;
            w.class = fresh.class;
            w.instance = fresh.instance;
        });
        self.needs_redraw = true;
    }

    /// Recomputes the layout and pushes it to the windows: sizes, positions, visibility, focus.
    pub fn apply_layout(&mut self) {
        let usable = self.usable_areas();
        self.tree.render(&usable);
        let focused = self.tree.focused(&Owner::User);

        let mut floating: Vec<(ConId, Window, Rect)> = Vec::new();
        for con in self.tree.all_windows() {
            let c = self.tree.get(con);
            let Some(id) = c.window.as_ref().and_then(|w| w.id) else { continue };
            let Some(window) = self.windows.get(id).cloned() else { continue };
            let visible = self.tree.is_window_visible(con);
            let abs = Rect::new(c.rect.x + c.window_rect.x, c.rect.y + c.window_rect.y, c.window_rect.width, c.window_rect.height);
            let is_floating = self.tree.is_floating(con);
            let fullscreen = c.fullscreen != ri3_tree::con::FullscreenMode::None;

            if let Some(x11) = window.x11_surface() {
                crate::xwayland::configure(x11, abs, visible, fullscreen, Some(con) == focused);
            } else if let Some(toplevel) = window.toplevel() {
                Self::configure_toplevel(toplevel, abs, is_floating, fullscreen, Some(con) == focused);
            }

            if visible {
                if is_floating {
                    floating.push((con, window, abs));
                } else {
                    let loc = (abs.x - window.geometry().loc.x, abs.y - window.geometry().loc.y);
                    self.space.map_element(window, loc, false);
                }
            } else {
                self.space.unmap_elem(&window);
            }
        }
        // Floating windows above tiling ones, in the tree's stacking order. Activation is set above, not by the
        // space.
        for (_, window, abs) in floating {
            let loc = (abs.x - window.geometry().loc.x, abs.y - window.geometry().loc.y);
            self.space.map_element(window, loc, false);
        }

        self.update_keyboard_focus();
        self.update_surface_scales();
        self.needs_redraw = true;
        self.arm_hidden_frames();
    }

    /// Pushes the tree's layout to a Wayland toplevel.
    fn configure_toplevel(toplevel: &ToplevelSurface, abs: Rect, is_floating: bool, fullscreen: bool, activated: bool) {
        toplevel.with_pending_state(|state| {
            if abs.width > 0 && abs.height > 0 {
                state.size = Some((abs.width, abs.height).into());
            }
            for tiled in [
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                if is_floating {
                    state.states.unset(tiled);
                } else {
                    state.states.set(tiled);
                }
            }
            if fullscreen {
                state.states.set(xdg_toplevel::State::Fullscreen);
            } else {
                state.states.unset(xdg_toplevel::State::Fullscreen);
            }
            if activated {
                state.states.set(xdg_toplevel::State::Activated);
            } else {
                state.states.unset(xdg_toplevel::State::Activated);
            }
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        } else {
            toplevel.send_configure();
        }
    }

    /// Gives keyboard focus to the user's focused window, if it changed.
    pub fn update_keyboard_focus(&mut self) {
        let target = self.layer_keyboard_focus().map(KeyboardFocusTarget::Surface).or_else(|| {
            self.tree
                .focused(&Owner::User)
                .and_then(|con| self.tree.get(con).window.as_ref().and_then(|w| w.id))
                .and_then(|id| self.windows.get(id))
                .and_then(|w| match w.x11_surface() {
                    Some(x11) => Some(KeyboardFocusTarget::from(x11.clone())),
                    None => w.toplevel().map(|t| KeyboardFocusTarget::Surface(t.wl_surface().clone())),
                })
        });
        if target == self.windows.keyboard_focus {
            return;
        }
        self.windows.keyboard_focus = target.clone();
        if let Some(KeyboardFocusTarget::X11(x11)) = &target {
            self.raise_x11(x11);
        }
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
    }

    /// Focuses the window under a click, like i3's click-to-focus.
    pub fn focus_window(&mut self, window: &Window) {
        let Some(con) = Windows::id_of(window).and_then(|id| self.tree.find_window(id)) else { return };
        if self.tree.focused(&Owner::User) != Some(con) {
            self.tree.focus(con, &Owner::User);
            self.apply_layout();
        }
    }
}
