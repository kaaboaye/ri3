//! Bridges windows (Wayland toplevels and X11 windows) and the i3 tree: managing new windows, taking closed ones
//! out, keyboard focus. Their sizes and positions come from [`crate::layout`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use foldhash::fast::RandomState as FastHash;

use ri3_tree::con::{AppFullscreen, FullscreenMode};
use ri3_tree::snapshot::Placement;
use ri3_tree::{ConId, Owner, WindowId, WindowInfo};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::{get_parent, with_states};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::xdg::dialog::ToplevelDialogHint;
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData};
use smithay::xwayland::X11Surface;

use crate::focus::{KeyboardFocusTarget, Withheld};
use crate::state::Ri3;

/// The tree's id for a window, stored in the smithay `Window`'s user data.
struct WindowIdData(WindowId);

/// What a toplevel asked for before it is managed, in the smithay `Window`'s user data: to open fullscreen, and on
/// which output.
#[derive(Default)]
struct OpensFullscreen(RefCell<Option<Option<Output>>>);

#[derive(Default)]
pub struct Windows {
    by_id: HashMap<WindowId, Window, FastHash>,
    /// Managed windows indexed by their root `wl_surface` object id for O(1) commit/save lookups.
    by_surface: HashMap<ObjectId, WindowId, FastHash>,
    next_id: u64,
    /// Toplevels created but not yet managed: they have not done their initial commit.
    pending: Vec<Window>,
    /// Toplevels that did, waiting for the end of the event loop iteration.
    new: Vec<Window>,
    /// When each toplevel was announced the first time, counted; see [`Windows::announced`].
    announced: HashMap<ObjectId, u64, FastHash>,
    announcements: u64,
    /// Managed Wayland windows that have drawn something.
    with_content: HashSet<WindowId, FastHash>,
    /// Override-redirect X11 windows (menus, tooltips), bottom to top: not in the tree, drawn above everything
    /// at their own position.
    pub unmanaged: Vec<Window>,
    /// What has keyboard focus, to avoid re-sending focus.
    pub keyboard_focus: Option<KeyboardFocusTarget>,
    /// The keyboard focus of a window that has not drawn yet, which it does not know of (see [`crate::focus`]).
    pub withheld: Option<Withheld>,
    /// The background color of each app's last picture (by app id or X11 class), for a new window of it that has not
    /// drawn yet (see `crate::render`).
    app_backgrounds: HashMap<String, [f32; 4]>,
}

impl Windows {
    pub fn get(&self, id: WindowId) -> Option<&Window> {
        self.by_id.get(&id)
    }

    pub fn id_of(window: &Window) -> Option<WindowId> {
        window.user_data().get::<WindowIdData>().map(|d| d.0)
    }

    /// Inserts a managed window into `by_id` and indexes its root `wl_surface`, if already associated.
    fn insert_managed(&mut self, id: WindowId, window: Window) {
        if let Some(surface) = window.wl_surface() {
            self.by_surface.insert(surface.id(), id);
        }
        self.by_id.insert(id, window);
    }

    /// Indexes an X11 window's newly associated `wl_surface` (Xwayland pairs it asynchronously).
    pub fn register_x11_surface(&mut self, x11: &X11Surface, surface: &WlSurface) {
        if let Some((&id, _)) = self.by_id.iter().find(|(_, w)| w.x11_surface() == Some(x11)) {
            self.by_surface.insert(surface.id(), id);
        }
    }

    /// The `WindowId` of the managed window whose root surface is `surface`, without cloning `Window`.
    pub fn id_by_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        let &id = self.by_surface.get(&surface.id())?;
        let window = self.by_id.get(&id)?;
        window.wl_surface().is_some_and(|s| *s == *surface).then_some(id)
    }

    /// Whether `surface` is that of a managed Wayland window that has not drawn anything yet.
    pub fn is_undrawn(&self, surface: &WlSurface) -> bool {
        self.id_by_surface(surface).is_some_and(|id| !self.has_content(id))
    }

    /// Whether every managed window already has contents on screen.
    pub fn all_have_content(&self) -> bool {
        self.with_content.len() >= self.by_id.len() && self.by_id.keys().all(|id| self.with_content.contains(id))
    }

    /// The managed or pending window whose (root) surface is `surface`, Wayland or X11.
    pub fn find_by_surface(&self, surface: &WlSurface) -> Option<Window> {
        if let Some(&id) = self.by_surface.get(&surface.id())
            && let Some(window) = self.by_id.get(&id)
            && window.wl_surface().is_some_and(|s| *s == *surface)
        {
            return Some(window.clone());
        }
        self.pending
            .iter()
            .chain(&self.new)
            .find(|w| w.wl_surface().is_some_and(|s| *s == *surface))
            .cloned()
    }

    /// The managed window of an X11 surface.
    pub fn find_x11(&self, surface: &X11Surface) -> Option<Window> {
        self.by_id.values().find(|w| w.x11_surface() == Some(surface)).cloned()
    }

    /// The X11 window, managed or not, that draws into `surface`.
    pub fn find_x11_by_surface(&self, surface: &WlSurface) -> Option<X11Surface> {
        let mut x11 = self.by_id.values().chain(&self.unmanaged).filter_map(|w| w.x11_surface());
        x11.find(|s| s.wl_surface().is_some_and(|s| s == *surface)).cloned()
    }

    /// The number of the last window that got one.
    pub fn last_id(&self) -> u64 {
        self.next_id
    }

    /// Numbers new windows after those of the previous ri3.
    pub fn continue_after(&mut self, last: u64) {
        self.next_id = last;
    }

    pub fn all(&self) -> impl Iterator<Item = &Window> {
        self.by_id.values()
    }

    /// When a toplevel announced itself with its first commit, counted from the start of this ri3: its order among its app's
    /// windows that `ri3-session` brings back after a restart, which announces them in the order the app made them.
    /// Hidden ones count too: the keeper brings them back as well.
    pub fn announced(&self, toplevel: &ToplevelSurface) -> Option<u64> {
        self.announced.get(&toplevel.xdg_toplevel().id()).copied()
    }

    /// Whether a Wayland window has drawn something.
    pub fn has_content(&self, id: WindowId) -> bool {
        self.with_content.contains(&id)
    }

    /// Remembers the background color of what `window` just drew for its app.
    pub fn note_app_background(&mut self, window: &Window, color: [f32; 4]) {
        let backgrounds = &mut self.app_backgrounds;
        with_app(window, |app| match backgrounds.get_mut(app) {
            Some(known) => *known = color,
            None => {
                backgrounds.insert(app.to_owned(), color);
            }
        });
    }

    /// The background color of the last picture of `window`'s app, see [`Windows::note_app_background`].
    pub fn app_background(&self, window: &Window) -> Option<[f32; 4]> {
        with_app(window, |app| self.app_backgrounds.get(app).copied()).flatten()
    }

    /// Whether a window chooses its own size and has not done so yet. It is not shown before that.
    pub fn is_unborn(&self, p: &Placement) -> bool {
        p.natural_size && !self.has_content(p.window) && self.get(p.window).is_some_and(|w| w.toplevel().is_some())
    }
}

/// The surface `surface` is part of.
pub fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}

type SizeLimits = (Option<(i32, i32)>, Option<(i32, i32)>);

fn toplevel_size_limits(toplevel: &ToplevelSurface) -> SizeLimits {
    let (min, max) = with_states(toplevel.wl_surface(), |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        (current.min_size, current.max_size)
    });
    let size = |s: smithay::utils::Size<i32, smithay::utils::Logical>| (s.w > 0 || s.h > 0).then_some((s.w, s.h));
    (size(min), size(max))
}

fn toplevel_info(toplevel: &ToplevelSurface) -> WindowInfo {
    let (title, app_id, parent, hint) = with_states(toplevel.wl_surface(), |states| {
        let data = states.data_map.get::<XdgToplevelSurfaceData>().unwrap().lock().unwrap();
        (data.title.clone(), data.app_id.clone(), data.parent.clone(), data.dialog_hint)
    });
    let (min_size, max_size) = toplevel_size_limits(toplevel);
    WindowInfo {
        class: app_id.clone(),
        instance: app_id,
        title,
        // A toplevel with a parent is a dialog, and so is one that says so (`xdg-dialog`); `transient_for` is resolved
        // by the caller.
        window_type: Some(window_type(parent.is_some(), hint).into()),
        modal: hint == ToplevelDialogHint::Modal,
        min_size,
        max_size,
        ..Default::default()
    }
}

fn window_type(has_parent: bool, hint: ToplevelDialogHint) -> &'static str {
    if has_parent || hint != ToplevelDialogHint::Unknown { "dialog" } else { "normal" }
}

fn dialog_hint(toplevel: &ToplevelSurface) -> ToplevelDialogHint {
    with_states(toplevel.wl_surface(), |states| {
        states.data_map.get::<XdgToplevelSurfaceData>().unwrap().lock().unwrap().dialog_hint
    })
}

fn toplevel_parent(toplevel: &ToplevelSurface) -> Option<WlSurface> {
    with_states(toplevel.wl_surface(), |states| {
        states.data_map.get::<XdgToplevelSurfaceData>().unwrap().lock().unwrap().parent.clone()
    })
}

impl Ri3 {
    /// Registers a new toplevel; it is managed on its initial commit, when its app id and title are known.
    pub fn add_toplevel(&mut self, window: Window) {
        tracing::debug!("new toplevel");
        self.windows.pending.push(window);
    }

    /// Called on every toplevel commit. The initial one announces the window, but clients may still describe it
    /// right after (portal dialogs name their parent then), so it is managed once all their requests are read.
    pub fn toplevel_announced(&mut self, surface: &WlSurface) {
        let is_it = |w: &mut Window| w.toplevel().is_some_and(|t| t.wl_surface() == surface);
        for window in self.windows.pending.extract_if(.., is_it) {
            if let Some(toplevel) = window.toplevel() {
                let count = &mut self.windows.announcements;
                self.windows.announced.entry(toplevel.xdg_toplevel().id()).or_insert_with(|| {
                    *count += 1;
                    *count
                });
            }
            self.windows.new.push(window);
        }
    }

    /// Manages the windows announced since the last call.
    pub fn manage_new_toplevels(&mut self) {
        for window in std::mem::take(&mut self.windows.new) {
            let Some(toplevel) = window.toplevel().cloned() else { continue };
            let mut info = toplevel_info(&toplevel);
            let parent = toplevel_parent(&toplevel).and_then(|p| self.windows.find_by_surface(&p));
            info.transient_for = parent.and_then(|w| Windows::id_of(&w));
            // Not for a window that comes back after a restart: the keeper repeats what the client asked for last, but
            // the user may have decided otherwise since, which the tree knows.
            if let Some(output) = window.user_data().get::<OpensFullscreen>().and_then(|wish| wish.0.take()) {
                info.fullscreen = true;
                info.fullscreen_output = output.map(|o| o.name());
            }
            self.manage_window(window, info);
        }
    }

    /// `xdg_toplevel.set_fullscreen` and `unset_fullscreen`: F11, the fullscreen button of a video. Only these tell the
    /// window that it is fullscreen (see [`AppFullscreen`]). Leaving gets back to the fullscreen of a command, if the
    /// window had that before; a window that was not told it is fullscreen has nothing to leave.
    pub fn toplevel_fullscreen_request(&mut self, surface: &ToplevelSurface, enable: bool, output: Option<Output>) {
        let Some(window) = self.windows.find_by_surface(surface.wl_surface()) else { return };
        let Some(con) = Windows::id_of(&window).and_then(|id| self.tree.find_window(id)) else {
            window.user_data().insert_if_missing(OpensFullscreen::default);
            let wish = window.user_data().get::<OpensFullscreen>().expect("just inserted");
            *wish.0.borrow_mut() = enable.then_some(output);
            return;
        };
        let told = surface.with_pending_state(|state| state.states.contains(xdg_toplevel::State::Fullscreen));
        match (enable, self.tree.get(con).app_fullscreen) {
            (true, _) | (false, AppFullscreen::Asked) => self.fullscreen_request(con, enable, output.as_ref()),
            (false, AppFullscreen::AskedInCommand) => {
                self.tree.set_app_fullscreen(con, AppFullscreen::No);
                self.apply_layout();
            }
            (false, AppFullscreen::No) => {}
        }
        // Clients wait for an answer. If the window's state is not what they were told last, the layout brings it,
        // now or after the one in flight; otherwise there is no other reason to send them anything.
        if told == self.tree.get(con).tells_fullscreen() {
            surface.send_configure();
        }
    }

    /// A managed window, or a taskbar for it, wants to enter or leave fullscreen, on `output` if it names one. Unlike
    /// after the `fullscreen` command, a Wayland window is told that it is fullscreen then.
    pub fn fullscreen_request(&mut self, con: ConId, enable: bool, output: Option<&Output>) {
        let mut commands = Vec::new();
        // A window in the scratchpad is on no output, and stays there.
        if let (true, Some(output), Some(current)) = (enable, output, self.output_of_con(con))
            && current != *output
        {
            commands.push(format!("move container to output \"{}\"", output.name()));
            if self.tree.focused(&Owner::User) == Some(con) {
                commands.push("focus".into());
            }
        }
        if (self.tree.get(con).fullscreen != FullscreenMode::None) != enable {
            commands.push(format!("fullscreen {}", if enable { "enable" } else { "disable" }));
        }
        let (before, asked) = (self.tree.get(con).app_fullscreen, self.tree.app_fullscreen_asked(con));
        if !commands.is_empty() {
            let owner = self.tree.get(con).owner.clone();
            let outcome = self.tree.run_command_str(&format!("[con_id={}] {}", con.0, commands.join(", ")), &owner);
            self.apply_effects(outcome.effects);
        }
        if enable {
            self.tree.set_app_fullscreen(con, asked);
        }
        if !commands.is_empty() || self.tree.get(con).app_fullscreen != before {
            self.apply_layout();
        }
    }

    /// Puts a new window (Wayland or X11) into the tree and lays it out.
    pub fn manage_window(&mut self, window: Window, mut info: WindowInfo) {
        if let Some(id) = self.returning_window(&window, info.class.as_deref(), info.title.as_deref())
            && let Some(con) = self.tree.find_window(id)
        {
            return self.take_back_window(window, info, id, con);
        }
        self.windows.next_id += 1;
        let id = WindowId(self.windows.next_id);
        window.user_data().insert_if_missing(|| WindowIdData(id));
        self.windows.insert_managed(id, window);
        self.scales_dirty = true;

        self.timings.cause(format!("{} opens", info.class.as_deref().unwrap_or("a window")));
        info.id = Some(id);
        info.title = self.title_for_tree(id, info.title.take());
        info.owner = Owner::User;
        // Nothing an agent does takes the user's focus.
        info.opens_unfocused = info.class.as_deref() == Some(crate::agent::APP_ID);
        let con = self.tree.manage(info);
        tracing::debug!(?id, ?con, "managed window");
        self.guard_new_window(con);
        if let Some(surface) = self.windows.get(id).and_then(|w| w.wl_surface()).map(|s| s.into_owned()) {
            self.apply_session_restore(con, &surface, id);
            self.toplevel_drag_managed(con, &surface);
        }
        if !self.map_x11_in_place(id, con, true) {
            return;
        }
        if self.tree.workspace_of(con).is_some_and(|ws| self.tree.is_visible_workspace(ws)) {
            self.note_window_opened();
        }
        self.apply_layout();
    }

    /// A window from before a restart: its container is still there.
    fn take_back_window(&mut self, window: Window, info: WindowInfo, id: WindowId, con: ConId) {
        window.user_data().insert_if_missing(|| WindowIdData(id));
        self.windows.insert_managed(id, window);
        self.layouts.window_back();
        self.scales_dirty = true;
        let title = self.title_for_tree(id, info.title);
        self.tree.update_window(con, |w| {
            w.title = title;
            (w.min_size, w.max_size) = (info.min_size, info.max_size);
        });
        if !self.map_x11_in_place(id, con, false) {
            return;
        }
        self.apply_layout();
        // The layout already has the window, it just was not there yet.
        self.show_layout();
    }

    pub fn remove_toplevel(&mut self, surface: &ToplevelSurface) {
        self.toplevel_drag_unmapped(surface.wl_surface());
        self.xdg_session_destroyed(surface.wl_surface());
        self.windows.announced.remove(&surface.xdg_toplevel().id());
        self.windows.pending.retain(|w| w.toplevel().is_none_or(|t| t != surface));
        self.windows.new.retain(|w| w.toplevel().is_none_or(|t| t != surface));
        let Some(window) = self.windows.find_by_surface(surface.wl_surface()) else { return };
        self.unmanage(&window);
    }

    /// Keeps what a window on screen shows, for as long as the layout on screen has it.
    pub fn keep_contents(&mut self, window: &Window) {
        if let Some(id) = Windows::id_of(window)
            && self.closing.get(id).is_none()
            && self.layouts.current().placement(id).is_some_and(|p| p.visible)
            && let Some(contents) = self.backend.contents_of(window)
        {
            self.closing.insert(id, contents);
        }
    }

    /// Takes a closed window out of the tree.
    pub fn unmanage(&mut self, window: &Window) {
        if let Some(surface) = window.wl_surface() {
            self.toplevel_drag_unmapped(&surface);
            self.xdg_session_snapshot(&surface);
        }
        let Some(id) = Windows::id_of(window) else { return };
        if self.windows.by_id.remove(&id).is_none() {
            return;
        }
        if let Some(surface) = window.wl_surface() {
            self.windows.by_surface.remove(&surface.id());
        } else {
            self.windows.by_surface.retain(|_, v| *v != id);
        }
        self.timings.cause(format!("{} closes", self.name_in_timings(id)));
        self.windows.with_content.remove(&id);
        self.icons.forget_window(id);
        self.shortcuts.forget(id);
        self.keep_contents(window);
        self.space.unmap_elem(window);
        self.surface_gen += 1;
        self.forget_in_layouts(id);
        if let Some(con) = self.tree.find_window(id) {
            self.agent_window_unmanaged(con);
            self.tree.close(con);
        }
        self.apply_layout();
    }

    pub fn update_toplevel_info(&mut self, surface: &ToplevelSurface) {
        let Some(window) = self.windows.find_by_surface(surface.wl_surface()) else { return };
        let Some(con) = Windows::id_of(&window).and_then(|id| self.tree.find_window(id)) else { return };
        self.timings.cause("a title");
        let fresh = toplevel_info(surface);
        let title = match Windows::id_of(&window) {
            Some(id) => self.title_for_tree(id, fresh.title),
            None => fresh.title,
        };
        self.tree.update_window(con, |w| {
            w.title = title;
            w.class = fresh.class;
            w.instance = fresh.instance;
        });
        self.apply_layout();
    }

    /// A window got another parent. One that has not drawn anything yet opens like any other dialog.
    pub fn toplevel_parent_changed(&mut self, surface: &ToplevelSurface) {
        let Some(window) = self.windows.find_by_surface(surface.wl_surface()) else { return };
        let Some(con) = Windows::id_of(&window).and_then(|id| self.tree.find_window(id)) else { return };
        let parent = toplevel_parent(surface).and_then(|p| self.windows.find_by_surface(&p));
        let transient_for = parent.and_then(|w| Windows::id_of(&w));
        let kind = window_type(transient_for.is_some(), dialog_hint(surface));
        self.tree.update_window(con, |w| {
            w.transient_for = transient_for;
            w.window_type = Some(kind.into());
        });
        if transient_for.is_some() && !self.tree.get(con).drawn {
            self.tree.float_automatically(con, &Owner::User);
        }
        self.apply_layout();
    }

    /// A window says it is a dialog, modal or not, or no longer (`xdg-dialog`). Like one that got a parent: it floats if
    /// it has not drawn anything yet; `for_window` rules see its new type.
    pub fn toplevel_dialog_changed(&mut self, surface: &ToplevelSurface) {
        let Some(window) = self.windows.find_by_surface(surface.wl_surface()) else { return };
        let Some(con) = Windows::id_of(&window).and_then(|id| self.tree.find_window(id)) else { return };
        let kind = window_type(toplevel_parent(surface).is_some(), dialog_hint(surface));
        self.tree.update_window(con, |w| w.window_type = Some(kind.into()));
        if kind == "dialog" && !self.tree.get(con).drawn {
            self.tree.float_automatically(con, &Owner::User);
        }
        self.apply_layout();
    }

    /// Called after a managed toplevel's commit was applied. A client takes a window off the screen by
    /// committing it without a buffer; it may show it again later, which starts like a new window.
    pub fn toplevel_committed(&mut self, window: &Window, surface: &WlSurface) {
        let has_buffer = || with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false);
        let Some(id) = Windows::id_of(window) else { return };
        // X11 windows are taken off the screen by unmapping them, which ends them here.
        if window.is_x11() && has_buffer() {
            self.windows.with_content.insert(id);
        }
        let Some(toplevel) = window.toplevel() else { return };
        if has_buffer() {
            if self.windows.with_content.insert(id) {
                self.give_withheld_focus(surface);
                self.float_fixed_size(id, toplevel);
            }
            self.window_drew(window);
        } else if self.windows.with_content.contains(&id) {
            let hidden = Window::new_wayland_window(toplevel.clone());
            self.unmanage(window);
            self.windows.pending.push(hidden);
        }
    }

    /// GTK 4 names the smallest and largest size only with the first picture, when the window is managed already.
    fn float_fixed_size(&mut self, id: WindowId, toplevel: &ToplevelSurface) {
        let (min_size, max_size) = toplevel_size_limits(toplevel);
        let fixed = matches!((min_size, max_size), (Some(min), Some(max)) if min == max && min.0 > 0 && min.1 > 0);
        let Some(con) = self.tree.find_window(id).filter(|&con| fixed && !self.tree.get(con).drawn) else { return };
        self.tree.update_window(con, |w| (w.min_size, w.max_size) = (min_size, max_size));
        if self.tree.float_automatically(con, &Owner::User) {
            self.apply_layout();
        }
    }

    /// Gives keyboard focus to the user's focused window, if it changed.
    pub fn update_keyboard_focus(&mut self) {
        let target = match self.lock_keyboard_focus() {
            Some(lock_target) => lock_target,
            // A question on the screen or an active keyboard InputCapture gets all keys.
            None if self.prompts.is_open() || self.is_capturing_capability(crate::eis::DEV_KEYBOARD) => None,
            None => self.tree_keyboard_focus(),
        };
        if target == self.windows.keyboard_focus {
            return;
        }
        self.windows.keyboard_focus = target.clone();
        self.dismiss_popups();
        if let Some(KeyboardFocusTarget::X11(x11)) = &target {
            self.raise_x11(x11);
        }
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
    }

    /// The keyboard target outside of a session lock: a launcher-like layer surface or the tree's focus.
    fn tree_keyboard_focus(&mut self) -> Option<KeyboardFocusTarget> {
        self.layer_keyboard_focus().map(KeyboardFocusTarget::Surface).or_else(|| {
            self.tree
                .focused(&Owner::User)
                // A criteria-based sibling command can focus a hidden workspace's
                // child in IPC. Like i3 (x.c:1405,1449), send it no keys.
                .filter(|&con| self.tree.get(con).mapped)
                .and_then(|con| self.tree.get(con).window.as_ref().and_then(|w| w.id))
                .and_then(|id| self.windows.get(id))
                .and_then(|w| match w.x11_surface() {
                    Some(x11) => Some(KeyboardFocusTarget::from(x11.clone())),
                    None => w.toplevel().map(|t| KeyboardFocusTarget::Surface(t.wl_surface().clone())),
                })
        })
    }
}

/// Calls `f` with the app of `window`: its Wayland app id or its X11 class.
fn with_app<T>(window: &Window, f: impl FnOnce(&str) -> T) -> Option<T> {
    if let Some(toplevel) = window.toplevel() {
        return with_states(toplevel.wl_surface(), |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>()?.lock().unwrap();
            data.app_id.as_deref().filter(|app| !app.is_empty()).map(f)
        });
    }
    let class = window.x11_surface()?.class();
    (!class.is_empty()).then(|| f(&class))
}
