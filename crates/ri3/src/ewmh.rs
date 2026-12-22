//! What X11 apps, pagers, `wmctrl` and `xdotool` read and ask of the window manager beyond what smithay's does
//! (EWMH and ICCCM), answered like i3 (its `ewmh.c` and `handle_client_message`):
//!
//! - The root window names the desktops (every workspace of the user's outputs, [`ri3_tree::ewmh`]), the current one
//!   and where each starts (`_NET_NUMBER_OF_DESKTOPS`, `_NET_DESKTOP_NAMES`, `_NET_CURRENT_DESKTOP`,
//!   `_NET_DESKTOP_VIEWPORT`), every X11 window its desktop (`_NET_WM_DESKTOP`) and whether it is sticky.
//!   `_NET_WORKAREA` is removed, as i3 does. smithay keeps `_NET_CLIENT_LIST` and `_NET_ACTIVE_WINDOW`.
//! - Requests: switching desktops (`_NET_CURRENT_DESKTOP`), closing (`_NET_CLOSE_WINDOW`), moving and resizing
//!   floating windows (`_NET_MOVERESIZE_WINDOW` like a configure request, `_NET_WM_MOVERESIZE` with the pointer),
//!   activation from pagers (`_NET_ACTIVE_WINDOW` with source 2 always focuses, other sources follow
//!   `focus_on_window_activation`), the frame's size before mapping (`_NET_REQUEST_FRAME_EXTENTS`, Java asks), and
//!   i3's own `I3_SYNC`, answered once everything that came before is done (tests wait for the window manager so).
//!   Requests smithay decodes arrive in [`crate::xwayland`]: sticky, desktops, iconic state, modal.
//! - `_NET_SUPPORTED` lists what i3 lists, and what smithay does on its own (ping, sync), not what ri3 ignores.
//!
//! smithay's window manager drops client messages it does not know. ri3's second connection to the X server hears
//! them too, as they go to every client that listens on the root window.

use std::collections::HashMap;

use ri3_keeper::x11::Impatient;
use ri3_tree::{ConId, Owner};
use smithay::reexports::x11rb::connection::Connection as _;
use smithay::reexports::x11rb::protocol::Event;
use smithay::reexports::x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask, PropMode, Window,
};
use smithay::reexports::x11rb::rust_connection::RustConnection;
use smithay::reexports::x11rb::wrapper::ConnectionExt as _;
use smithay::xwayland::X11Surface;
use smithay::xwayland::xwm::{ResizeEdge, SpaceAssignment};

use crate::state::Ri3;

smithay::reexports::x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _NET_SUPPORTED,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_NAME,
        _NET_WM_VISIBLE_NAME,
        _NET_WM_MOVERESIZE,
        _NET_WM_STATE,
        _NET_WM_STATE_STICKY,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_DEMANDS_ATTENTION,
        _NET_WM_STATE_MODAL,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_FOCUSED,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_WINDOW_TYPE_TOOLBAR,
        _NET_WM_WINDOW_TYPE_SPLASH,
        _NET_WM_WINDOW_TYPE_MENU,
        _NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
        _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_WM_WINDOW_TYPE_TOOLTIP,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WM_DESKTOP,
        _NET_WM_STRUT_PARTIAL,
        _NET_CLIENT_LIST,
        _NET_CLIENT_LIST_STACKING,
        _NET_CURRENT_DESKTOP,
        _NET_NUMBER_OF_DESKTOPS,
        _NET_DESKTOP_NAMES,
        _NET_DESKTOP_VIEWPORT,
        _NET_ACTIVE_WINDOW,
        _NET_CLOSE_WINDOW,
        _NET_MOVERESIZE_WINDOW,
        _NET_REQUEST_FRAME_EXTENTS,
        _NET_FRAME_EXTENTS,
        _NET_WM_PING,
        _NET_WM_SYNC_REQUEST,
        _NET_WM_SYNC_REQUEST_COUNTER,
        _NET_WORKAREA,
        WM_STATE,
        UTF8_STRING,
        I3_SYNC,
    }
}

/// `_NET_MOVERESIZE_WINDOW`: which of x, y, width and height the request has.
const MOVERESIZE_X: u32 = 1 << 8;
const MOVERESIZE_Y: u32 = 1 << 9;
const MOVERESIZE_WIDTH: u32 = 1 << 10;
const MOVERESIZE_HEIGHT: u32 = 1 << 11;
/// `_NET_ACTIVE_WINDOW` from a pager or taskbar, which the user clicked.
const SOURCE_PAGER: u32 = 2;
/// ICCCM's `WM_STATE` values.
const NORMAL_STATE: u32 = 1;

/// What the root window and the windows were told last, so only changes are written.
pub struct Ewmh {
    pub atoms: Atoms,
    root: Window,
    names: Option<Vec<String>>,
    viewports: Option<Vec<u32>>,
    current: Option<u32>,
    /// `_NET_WM_DESKTOP` of every managed window, by X11 id.
    desktops: HashMap<Window, Option<u32>>,
    /// `_NET_WM_VISIBLE_NAME` of every managed window that currently has one (set by `title_format`).
    visible_names: HashMap<Window, String>,
}

impl Ewmh {
    /// Takes over the root window's EWMH properties and starts listening for requests there.
    pub fn new(conn: &RustConnection<Impatient>, sync: bool) -> Result<Ewmh, Box<dyn std::error::Error>> {
        let _asking = ri3_keeper::x11::asking("the atoms of EWMH");
        let atoms = Atoms::new(conn)?.reply()?;
        let root = conn.setup().roots.first().ok_or("no screen")?.root;
        let a = &atoms;
        let mut supported = vec![
            a._NET_SUPPORTED,
            a._NET_SUPPORTING_WM_CHECK,
            a._NET_WM_NAME,
            a._NET_WM_VISIBLE_NAME,
            a._NET_WM_MOVERESIZE,
            a._NET_WM_STATE_STICKY,
            a._NET_WM_STATE_FULLSCREEN,
            a._NET_WM_STATE_DEMANDS_ATTENTION,
            a._NET_WM_STATE_MODAL,
            a._NET_WM_STATE_HIDDEN,
            a._NET_WM_STATE_FOCUSED,
            a._NET_WM_STATE_MAXIMIZED_VERT,
            a._NET_WM_STATE_MAXIMIZED_HORZ,
            a._NET_WM_STATE,
            a._NET_WM_WINDOW_TYPE,
            a._NET_WM_WINDOW_TYPE_NORMAL,
            a._NET_WM_WINDOW_TYPE_DOCK,
            a._NET_WM_WINDOW_TYPE_DIALOG,
            a._NET_WM_WINDOW_TYPE_UTILITY,
            a._NET_WM_WINDOW_TYPE_TOOLBAR,
            a._NET_WM_WINDOW_TYPE_SPLASH,
            a._NET_WM_WINDOW_TYPE_MENU,
            a._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
            a._NET_WM_WINDOW_TYPE_POPUP_MENU,
            a._NET_WM_WINDOW_TYPE_TOOLTIP,
            a._NET_WM_WINDOW_TYPE_NOTIFICATION,
            a._NET_WM_DESKTOP,
            a._NET_WM_STRUT_PARTIAL,
            a._NET_CLIENT_LIST,
            a._NET_CLIENT_LIST_STACKING,
            a._NET_CURRENT_DESKTOP,
            a._NET_NUMBER_OF_DESKTOPS,
            a._NET_DESKTOP_NAMES,
            a._NET_DESKTOP_VIEWPORT,
            a._NET_ACTIVE_WINDOW,
            a._NET_CLOSE_WINDOW,
            a._NET_MOVERESIZE_WINDOW,
            a._NET_REQUEST_FRAME_EXTENTS,
            a._NET_FRAME_EXTENTS,
            a._NET_WM_PING,
        ];
        if sync {
            supported.extend([a._NET_WM_SYNC_REQUEST, a._NET_WM_SYNC_REQUEST_COUNTER]);
        }
        conn.change_property32(PropMode::REPLACE, root, a._NET_SUPPORTED, AtomEnum::ATOM, &supported)?;
        // Display managers leave it behind; it means nothing with workspaces of their own per output.
        conn.delete_property(root, a._NET_WORKAREA)?;
        // Requests to the window manager go to whoever listens on the root window for either of these.
        let listen = ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY);
        conn.change_window_attributes(root, &listen)?.check()?;
        Ok(Ewmh {
            atoms,
            root,
            names: None,
            viewports: None,
            current: None,
            desktops: HashMap::new(),
            visible_names: HashMap::new(),
        })
    }
}

/// Puts a property in place unless it says that already.
fn update<T: PartialEq + Clone>(last: &mut Option<T>, now: T, write: impl FnOnce(&T)) {
    if last.as_ref() != Some(&now) {
        write(&now);
        *last = Some(now);
    }
}

/// Sets `_NET_CURRENT_DESKTOP` (`atom` on `root`) to `now` where `last`, what it was set to, is another. Like i3, it keeps
/// the last one while no desktop has the focus.
fn update_current_desktop(conn: &RustConnection<Impatient>, root: Window, atom: u32, last: &mut Option<u32>, now: Option<u32>) {
    if let Some(now) = now.filter(|&c| *last != Some(c)) {
        let _ = conn.change_property32(PropMode::REPLACE, root, atom, AtomEnum::CARDINAL, &[now]);
        *last = Some(now);
    }
}

impl Ri3 {
    /// [`Ri3::update_ewmh`] after a change of focus alone, which changes nothing else X11 apps read of ri3
    /// (`_NET_ACTIVE_WINDOW` is smithay's, `_NET_WM_STATE_FOCUSED` each window's configure): the current desktop. For
    /// [`Ri3::apply_pointer_focus`], which does the full one where the tree changed in other ways too.
    pub fn update_ewmh_focus(&mut self) {
        let Some(x) = self.xwayland.conn.as_mut() else { return };
        let Some(ewmh) = x.ewmh.as_mut() else { return };
        let current = self.tree.focused(&Owner::User).and_then(|f| self.tree.ewmh_desktop_of(f));
        update_current_desktop(&x.conn, ewmh.root, ewmh.atoms._NET_CURRENT_DESKTOP, &mut ewmh.current, current);
        let _ = x.conn.flush();
    }

    /// Brings what X11 apps read about desktops and windows in line with the tree. Runs after every change of it.
    pub fn update_ewmh(&mut self) {
        if self.xwayland.conn.as_ref().and_then(|x| x.ewmh.as_ref()).is_none() {
            return;
        }
        self.x11_messages();
        if self.xwayland.conn.as_ref().and_then(|x| x.ewmh.as_ref()).is_none() {
            return;
        }
        let tree = &self.tree;
        let desktops = tree.ewmh_desktops();
        let names: Vec<String> = desktops.iter().map(|&ws| tree.get(ws).name().to_string()).collect();
        let viewports: Vec<u32> = desktops
            .iter()
            .filter_map(|&ws| tree.output_of(ws))
            .flat_map(|o| [tree.get(o).rect.x.max(0) as u32, tree.get(o).rect.y.max(0) as u32])
            .collect();
        let current = tree.focused(&Owner::User).and_then(|f| tree.ewmh_desktop_of(f));
        struct WindowEwmh {
            surface: X11Surface,
            is_dock: bool,
            desktop: Option<u32>,
            sticky: bool,
            visible_name: Option<String>,
        }
        let windows: Vec<WindowEwmh> = self
            .windows
            .all()
            .filter_map(|w| {
                let surface = w.x11_surface()?.clone();
                let con = crate::windows::Windows::id_of(w).and_then(|id| tree.find_window(id))?;
                Some(WindowEwmh {
                    surface,
                    is_dock: tree.is_dock(con),
                    desktop: tree.ewmh_wm_desktop(con),
                    sticky: tree.get(con).sticky,
                    visible_name: tree.formatted_title(con),
                })
            })
            .collect();
        let Some(x) = self.xwayland.conn.as_mut() else { return };
        let Some(ewmh) = x.ewmh.as_mut() else { return };
        let (conn, root, a) = (&x.conn, ewmh.root, &ewmh.atoms);
        update(&mut ewmh.names, names, |names| {
            let _ = conn.change_property32(PropMode::REPLACE, root, a._NET_NUMBER_OF_DESKTOPS, AtomEnum::CARDINAL, &[
                names.len() as u32,
            ]);
            let bytes: Vec<u8> = names.iter().flat_map(|n| n.bytes().chain([0])).collect();
            let _ = conn.change_property8(PropMode::REPLACE, root, a._NET_DESKTOP_NAMES, a.UTF8_STRING, &bytes);
        });
        update(&mut ewmh.viewports, viewports, |v| {
            let _ = conn.change_property32(PropMode::REPLACE, root, a._NET_DESKTOP_VIEWPORT, AtomEnum::CARDINAL, v);
        });
        update_current_desktop(conn, root, a._NET_CURRENT_DESKTOP, &mut ewmh.current, current);
        let mut seen = Vec::with_capacity(windows.len());
        for WindowEwmh { surface, is_dock, desktop, sticky, visible_name } in windows {
            let window = surface.window_id();
            seen.push(window);
            if !is_dock && ewmh.desktops.get(&window) != Some(&desktop) {
                let _ = match desktop {
                    Some(d) => conn.change_property32(PropMode::REPLACE, window, a._NET_WM_DESKTOP, AtomEnum::CARDINAL, &[d]),
                    None => conn.delete_property(window, a._NET_WM_DESKTOP),
                };
                ewmh.desktops.insert(window, desktop);
            }
            if surface.is_sticky() != sticky {
                let _ = surface.set_sticky(sticky);
            }
            match visible_name {
                Some(name) if ewmh.visible_names.get(&window) != Some(&name) => {
                    let _ = conn.change_property8(
                        PropMode::REPLACE,
                        window,
                        a._NET_WM_VISIBLE_NAME,
                        a.UTF8_STRING,
                        name.as_bytes(),
                    );
                    ewmh.visible_names.insert(window, name);
                }
                None if ewmh.visible_names.remove(&window).is_some() => {
                    let _ = conn.delete_property(window, a._NET_WM_VISIBLE_NAME);
                }
                _ => {}
            }
        }
        ewmh.desktops.retain(|w, _| seen.contains(w));
        ewmh.visible_names.retain(|w, _| seen.contains(w));
        let _ = conn.flush();
    }

    /// Answers the requests that came in on ri3's own X11 connection.
    pub fn x11_messages(&mut self) {
        let Some(x) = self.xwayland.conn.as_ref() else { return };
        for message in x.take_messages() {
            self.x11_client_message(message);
        }
    }

    fn x11_client_message(&mut self, message: ClientMessageEvent) {
        let Some(a) = self.xwayland.conn.as_ref().and_then(|x| x.ewmh.as_ref()).map(|e| e.atoms) else { return };
        if message.format != 32 {
            return;
        }
        let data = message.data.as_data32();
        let surface = self.x11_surface_by_id(message.window);
        let con = surface.as_ref().and_then(|s| self.x11_con(s));
        let kind = message.type_;
        if kind == a._NET_CURRENT_DESKTOP {
            if let Some(ws) = self.tree.ewmh_desktop(data[0]) {
                self.run_user_command(&format!("[con_id={}] focus workspace", ws.0));
            }
        } else if kind == a._NET_CLOSE_WINDOW {
            if let Some(con) = con {
                if self.tree.is_dock(con) {
                    if let Some(surface) = surface {
                        self.kill_x11(&surface, ri3_config::command::KillMode::Window);
                    }
                } else {
                    self.run_on_con(con, "kill");
                }
            }
        } else if kind == a._NET_MOVERESIZE_WINDOW {
            let Some(surface) = surface else { return };
            let flags = data[0];
            let value = |bit: u32, i: usize| (flags & bit != 0).then_some(data[i]);
            let position = (value(MOVERESIZE_X, 1).map(|v| v as i32), value(MOVERESIZE_Y, 2).map(|v| v as i32));
            let size = (value(MOVERESIZE_WIDTH, 3), value(MOVERESIZE_HEIGHT, 4));
            self.x11_configure_request(&surface, position, size);
        } else if kind == a._NET_REQUEST_FRAME_EXTENTS {
            // An estimate, as in i3: left, right, top, bottom.
            let border = self.tree.settings.default_border_width.max(0) as u32;
            let extents = [border, border, self.tree.settings.deco_height.max(0) as u32, border];
            if let Some(x) = self.xwayland.conn.as_ref() {
                let conn = &x.conn;
                let _ = conn.change_property32(PropMode::REPLACE, message.window, a._NET_FRAME_EXTENTS, AtomEnum::CARDINAL, &extents);
                let _ = conn.flush();
            }
        } else if kind == a._NET_ACTIVE_WINDOW {
            let Some(con) = con else { return };
            self.x11_activation(con, data[0] == SOURCE_PAGER);
        } else if kind == a.I3_SYNC {
            // After the rest of this round, in which smithay's window manager handles its copies of earlier requests.
            let (window, random) = (data[0], data[1]);
            self.loop_handle.insert_idle(move |state| state.x11_sync_answer(window, random));
        }
    }

    /// i3's answer to `I3_SYNC`: the same message, to the window that asked.
    fn x11_sync_answer(&mut self, window: Window, random: u32) {
        let Some(x) = self.xwayland.conn.as_ref() else { return };
        let Some(ewmh) = x.ewmh.as_ref() else { return };
        let answer = ClientMessageEvent::new(32, window, ewmh.atoms.I3_SYNC, [window, random, 0, 0, 0]);
        let _ = x.conn.send_event(false, window, EventMask::NO_EVENT, answer);
        let _ = x.conn.flush();
    }

    fn x11_surface_by_id(&self, window: Window) -> Option<X11Surface> {
        self.windows.all().filter_map(|w| w.x11_surface()).find(|s| s.window_id() == window).cloned()
    }

    /// `_NET_ACTIVE_WINDOW`. A pager's request is the user's: it shows the window wherever it is, also in the scratchpad.
    /// An app's follows `focus_on_window_activation`, and is ignored for one in the scratchpad.
    pub fn x11_activation(&mut self, con: ConId, from_pager: bool) {
        let Some(ws) = self.tree.workspace_of(con) else { return };
        if from_pager {
            self.run_on_con(con, "focus");
        } else if !self.tree.get(ws).is_internal() {
            self.activation_request(con);
        }
    }

    /// `_NET_WM_DESKTOP` from a client: to another desktop, or onto all of them (floating and sticky).
    pub fn x11_desktop_request(&mut self, surface: &X11Surface, assignment: SpaceAssignment) {
        let Some(con) = self.x11_con(surface).filter(|&c| !self.tree.is_dock(c)) else { return };
        match assignment {
            SpaceAssignment::All => {
                self.tree.stick_to_all_desktops(con);
                self.apply_layout();
            }
            SpaceAssignment::Single(index) => {
                if let Some(ws) = self.tree.ewmh_desktop(index) {
                    let name = self.tree.get(ws).name().replace('\\', "\\\\").replace('"', "\\\"");
                    self.run_on_con(con, &format!("move --no-auto-back-and-forth container to workspace \"{name}\""));
                }
            }
        }
    }

    /// `WM_CHANGE_STATE` to iconic: refused, as i3 does. Wine waits for the answer and would hang otherwise.
    pub fn x11_iconify_request(&mut self, surface: &X11Surface) {
        let Some(x) = self.xwayland.conn.as_ref() else { return };
        let Some(ewmh) = x.ewmh.as_ref() else { return };
        let state = ewmh.atoms.WM_STATE;
        let _ = x.conn.change_property32(PropMode::REPLACE, surface.window_id(), state, state, &[NORMAL_STATE, 0]);
        let _ = x.conn.flush();
    }

    /// `_NET_WM_MOVERESIZE`: a floating window is moved or resized with the pointer, as if by `floating_modifier`.
    pub fn x11_drag_request(&mut self, surface: &X11Surface, edge: Option<ResizeEdge>) {
        if let Some(con) = self.x11_con(surface).filter(|&c| !self.tree.is_dock(c)) {
            self.client_drag(con, edge.is_some(), None);
        }
    }
}

/// Reads what has arrived on the connection: the client messages, for [`Ri3::x11_messages`].
pub fn read_events(conn: &RustConnection<Impatient>, into: &mut Vec<ClientMessageEvent>) {
    while let Ok(Some(event)) = conn.poll_for_event() {
        if let Event::ClientMessage(message) = event {
            into.push(message);
        }
    }
}
