//! Smaller protocols a daily session relies on, each mostly glue to smithay:
//!
//! - `wlr-data-control` and `ext-data-control`: clipboard managers and `wl-paste --watch` see and set the
//!   clipboard and the primary selection without a focused window.
//! - `xdg-activation-v1`: apps (notifications, launchers, a second instance of an app) ask for one of their
//!   windows to be focused; handled by i3's `focus_on_window_activation`, like `_NET_ACTIVE_WINDOW` for X11.
//! - `wp-cursor-shape-v1`: clients name the pointer image instead of drawing it.
//! - `pointer-constraints` and `relative-pointer`: games and 3D tools lock or confine the pointer and read raw
//!   motion. A constraint is activated while its surface has the pointer (see [`Ri3::pointer_constraint`]).
//! - `presentation-time`: video players and games learn when frames reach the screen.
//! - `single-pixel-buffer`, `xdg-foreign` (portal dialogs parented to the app's window), `xdg-toplevel-icon`
//!   (accepted; ri3 draws no icons yet) and KDE's server-decoration (Qt/KDE apps: server side, like
//!   `xdg-decoration`).
//! - `xdg-dialog`: a toplevel that says it is a dialog floats like other dialogs, modal or not (see
//!   [`crate::windows`]). `xdg-system-bell`: the bell makes a window that does not have the focus urgent, as terminals
//!   do on X11; one without a window rings nowhere.
//! - `content-type`: while a window shows video or a game, its monitor draws each frame right after the previous one
//!   instead of as late as possible (what `RI3_LATE_FRAMES=0` does everywhere), which keeps their pace even.
//! - `alpha-modifier` (smithay's surface elements apply it), `wl_fixes`, `pointer-warp` (honored for the surface
//!   with the pointer, or holding it, at the serial of its last enter, inside the surface).
//! - `pointer-gestures`: touchpad swipes, pinches and holds reach the client under the pointer.
//!
//! Agent sessions are separate ri3 processes with their own globals, so nothing here reaches across sessions.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::time::Duration;

use smithay::backend::renderer::element::RenderElementStates;
use smithay::desktop::utils::{OutputPresentationFeedback, surface_presentation_feedback_flags_from_states};
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::PointerHandle;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::{
    Mode as KdeMode, OrgKdeKwinServerDecoration,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource, WEnum, Weak};
use smithay::utils::{Clock, Logical, Monotonic, Point, Time};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, PointerConstraintsState, with_pointer_constraint,
};
use smithay::wayland::presentation::{PresentationFeedbackCachedState, PresentationState, Refresh};
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::{ext_data_control, wlr_data_control};
use smithay::wayland::compositor::{SurfaceData, with_states};
use smithay::wayland::shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState};
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use smithay::wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState};
use smithay::wayland::xdg_toplevel_icon::{XdgToplevelIconHandler, XdgToplevelIconManager};
use smithay::wayland::alpha_modifier::AlphaModifierState;
use smithay::wayland::content_type::{ContentTypeState, ContentTypeSurfaceCachedState};
use smithay::wayland::fixes::FixesState;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::pointer_warp::{PointerWarpHandler, PointerWarpManager};
use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::wayland::shell::xdg::dialog::{ToplevelDialogHint, XdgDialogHandler, XdgDialogState};
use smithay::wayland::tablet_manager::TabletManagerState;
use smithay::wayland::xdg_system_bell::{XdgSystemBellHandler, XdgSystemBellState};
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type as ContentType;
use smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer;
use smithay::utils::Serial;

use ri3_config::config::FocusOnWindowActivation;
use ri3_tree::ConId;

use crate::state::Ri3;
use crate::windows::Windows;

fn may_read_clipboard(client: &smithay::reexports::wayland_server::Client) -> bool {
    crate::security::may(client, crate::security::Capability::Clipboard)
}

/// Activation tokens older than this are ignored, so a stale token cannot steal focus much later.
const ACTIVATION_TOKEN_TTL: Duration = Duration::from_secs(60);

pub struct Protocols {
    pub wlr_data_control: wlr_data_control::DataControlState,
    pub ext_data_control: ext_data_control::DataControlState,
    pub activation: XdgActivationState,
    pub foreign: XdgForeignState,
    pub kde_decoration: KdeDecorationState,
    /// The clock presentation feedback is reported in (`CLOCK_MONOTONIC`).
    pub clock: Clock<Monotonic>,
    /// The surfaces whose last commit asked when it will be on the monitor and have not been told yet (see
    /// [`Ri3::take_presentation_feedback`]).
    asking: RefCell<Vec<Weak<WlSurface>>>,
    _presentation: PresentationState,
    _cursor_shape: CursorShapeManagerState,
    _relative_pointer: RelativePointerManagerState,
    _pointer_constraints: PointerConstraintsState,
    /// A client asked for a pointer lock or confinement since ri3 started: before that, no surface can have one, and a
    /// motion of the pointer does not look.
    pub any_constraints: bool,
    _single_pixel_buffer: SinglePixelBufferState,
    _toplevel_icon: XdgToplevelIconManager,
    _dialog: XdgDialogState,
    _system_bell: XdgSystemBellState,
    _content_type: ContentTypeState,
    _alpha_modifier: AlphaModifierState,
    _fixes: FixesState,
    _pointer_warp: PointerWarpManager,
    _pointer_gestures: PointerGesturesState,
    _tablet_manager: Option<TabletManagerState>,
    _security_context: smithay::wayland::security_context::SecurityContextState,
}

impl Protocols {
    pub fn new(
        dh: &DisplayHandle,
        primary_selection: &smithay::wayland::selection::primary_selection::PrimarySelectionState,
        advertise_tablet: bool,
    ) -> Protocols {
        let clock = Clock::<Monotonic>::new();
        Protocols {
            wlr_data_control: wlr_data_control::DataControlState::new::<Ri3, _>(dh, Some(primary_selection), may_read_clipboard),
            ext_data_control: ext_data_control::DataControlState::new::<Ri3, _>(dh, Some(primary_selection), may_read_clipboard),
            activation: XdgActivationState::new::<Ri3>(dh),
            foreign: XdgForeignState::new::<Ri3>(dh),
            kde_decoration: KdeDecorationState::new::<Ri3>(
                dh,
                smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode::Server,
            ),
            _presentation: PresentationState::new::<Ri3>(dh, clock.id() as u32),
            clock,
            asking: RefCell::default(),
            _cursor_shape: CursorShapeManagerState::new::<Ri3>(dh),
            _relative_pointer: RelativePointerManagerState::new::<Ri3>(dh),
            _pointer_constraints: PointerConstraintsState::new::<Ri3>(dh),
            any_constraints: false,
            _single_pixel_buffer: SinglePixelBufferState::new::<Ri3>(dh),
            _toplevel_icon: XdgToplevelIconManager::new::<Ri3>(dh),
            _dialog: XdgDialogState::new::<Ri3>(dh),
            _system_bell: XdgSystemBellState::new::<Ri3>(dh),
            _content_type: ContentTypeState::new::<Ri3>(dh),
            _alpha_modifier: AlphaModifierState::new::<Ri3>(dh),
            _fixes: FixesState::new::<Ri3>(dh),
            _pointer_warp: PointerWarpManager::new::<Ri3>(dh),
            _pointer_gestures: PointerGesturesState::new::<Ri3>(dh),
            _tablet_manager: advertise_tablet.then(|| TabletManagerState::new::<Ri3>(dh)),
            _security_context: crate::security::create_global(dh),
        }
    }
}

impl wlr_data_control::DataControlHandler for Ri3 {
    fn data_control_state(&mut self) -> &mut wlr_data_control::DataControlState {
        &mut self.protocols.wlr_data_control
    }
}

impl ext_data_control::DataControlHandler for Ri3 {
    fn data_control_state(&mut self) -> &mut ext_data_control::DataControlState {
        &mut self.protocols.ext_data_control
    }
}

impl smithay::input::tablet::TabletSeatHandler for Ri3 {
    type ToolFocus = WlSurface;

    fn tablet_tool_image(
        &mut self,
        _tool: &smithay::backend::input::TabletToolDescriptor,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.set_tablet_tool_cursor(image);
    }
}

impl XdgForeignHandler for Ri3 {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.protocols.foreign
    }
}

impl XdgToplevelIconHandler for Ri3 {}

impl KdeDecorationHandler for Ri3 {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.protocols.kde_decoration
    }

    fn new_decoration(&mut self, surface: &WlSurface, _decoration: &OrgKdeKwinServerDecoration) {
        last_decoration_request(surface, None);
    }

    /// Like `xdg-decoration`: ri3 draws titlebars and borders itself, whatever the client asks for. It says so once for
    /// each thing a client asks: Thunderbird repeats its request after every answer, forever.
    fn request_mode(&mut self, surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration, mode: WEnum<KdeMode>) {
        if last_decoration_request(surface, Some(mode)) != Some(mode) {
            decoration.mode(KdeMode::Server);
        }
    }
}

/// Remembers what a client asked for last for `surface`. Returns what that was before.
fn last_decoration_request(surface: &WlSurface, mode: Option<WEnum<KdeMode>>) -> Option<WEnum<KdeMode>> {
    #[derive(Default)]
    struct LastRequest(Mutex<Option<WEnum<KdeMode>>>);
    with_states(surface, |states| {
        std::mem::replace(&mut *states.data_map.get_or_insert_threadsafe(LastRequest::default).0.lock().unwrap(), mode)
    })
}

impl XdgActivationHandler for Ri3 {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.protocols.activation
    }

    fn request_activation(&mut self, token: XdgActivationToken, data: XdgActivationTokenData, surface: WlSurface) {
        self.protocols.activation.remove_token(&token);
        if data.timestamp.elapsed() > ACTIVATION_TOKEN_TTL {
            return;
        }
        let con = self.windows.find_by_surface(&surface).and_then(|w| Windows::id_of(&w)).and_then(|id| self.tree.find_window(id));
        if let Some(con) = con {
            self.activation_request(con);
        }
    }
}

impl Ri3 {
    /// A window asked to be activated (`xdg-activation` or X11's `_NET_ACTIVE_WINDOW`): i3's
    /// `focus_on_window_activation` decides between focusing it and marking it urgent.
    pub fn activation_request(&mut self, con: ConId) {
        if self.tree.is_dock(con) || self.tree.focused(&self.tree.get(con).owner) == Some(con) {
            return;
        }
        let visible = self.tree.workspace_of(con).is_some_and(|ws| self.tree.is_visible_workspace(ws));
        match self.config.config.focus_on_window_activation {
            FocusOnWindowActivation::Focus => self.run_on_con(con, "focus"),
            FocusOnWindowActivation::Smart if visible => self.run_on_con(con, "focus"),
            FocusOnWindowActivation::Smart | FocusOnWindowActivation::Urgent => {
                self.tree.update_window(con, |w| w.urgent = true);
                self.needs_redraw = true;
            }
            FocusOnWindowActivation::None => {}
        }
    }

    /// Whether `surface` has any pointer constraint registered for `pointer`.
    pub fn has_pointer_constraint(&self, surface: &WlSurface, pointer: &PointerHandle<Ri3>) -> bool {
        self.protocols.any_constraints && with_pointer_constraint(surface, pointer, |c| c.is_some())
    }

    /// Activates the pointer constraint of the surface under the pointer once the pointer is inside its region
    /// (smithay deactivates it when the surface loses the pointer). Returns how the constraint limits motion.
    pub fn pointer_constraint(
        &self,
        pointer: &PointerHandle<Ri3>,
        under: Option<&(WlSurface, Point<f64, Logical>)>,
    ) -> ActiveConstraint {
        let Some((surface, origin)) = under else { return ActiveConstraint::None };
        let local = pointer.current_location() - *origin;
        with_pointer_constraint(surface, pointer, |constraint| {
            let Some(constraint) = constraint else { return ActiveConstraint::None };
            let inside = constraint.region().is_none_or(|r| r.contains(local.to_i32_round()));
            if !inside {
                return ActiveConstraint::None;
            }
            if !constraint.is_active() {
                constraint.activate();
            }
            match &*constraint {
                PointerConstraint::Locked(_) => ActiveConstraint::Locked,
                PointerConstraint::Confined(confined) => {
                    ActiveConstraint::Confined(surface.clone(), *origin, confined.region().cloned())
                }
            }
        })
    }

    /// Notes a surface whose commit asks when it will be on the monitor (`wp_presentation.feedback`). Every commit that
    /// takes effect comes here, also that of a synchronized subsurface with its parent's and one that waited for its
    /// buffer, so a surface with feedback to take is always among them.
    pub fn note_presentation_asked(&self, surface: &WlSurface) {
        if !with_states(surface, asks_for_presentation) {
            return;
        }
        let mut asking = self.protocols.asking.borrow_mut();
        if !asking.iter().any(|known| known.id() == surface.id()) {
            asking.push(surface.downgrade());
        }
    }

    /// Tells clients whose surfaces were just drawn on `output` when that happened (`presentation-time`), and whether
    /// any of them asked to hear it. Looks through the surfaces on `output` only while one asks, which most apps do not
    /// (a terminal, a toolkit without it): each frame of one that draws among 10 windows otherwise went through all of
    /// them, 6 % of ri3's instructions. One missed would only hear `discarded` with its next such commit.
    pub fn take_presentation_feedback(
        &self,
        output: &Output,
        elements: &RenderElementStates,
    ) -> (OutputPresentationFeedback, bool) {
        let mut feedback = OutputPresentationFeedback::new(output);
        if self.protocols.asking.borrow().is_empty() {
            return (feedback, false);
        }
        let asked = Cell::new(false);
        let flags = |surface: &WlSurface, states: &SurfaceData| {
            asked.set(asked.get() || asks_for_presentation(states));
            surface_presentation_feedback_flags_from_states(surface, None, elements)
        };
        let primary = |_: &WlSurface, _: &_| Some(output.clone());
        for window in self.space.elements_on_output(output) {
            window.take_presentation_feedback(&mut feedback, primary, |s, states| flags(s, states));
        }
        for layer in layer_map_for_output(output).layers() {
            layer.take_presentation_feedback(&mut feedback, primary, |s, states| flags(s, states));
        }
        self.take_feedback_above(&mut feedback, output, flags);
        if let Some(lock) = self.lock_surface(output) {
            smithay::desktop::utils::take_presentation_feedback_surface_tree(
                lock.wl_surface(),
                &mut feedback,
                primary,
                |s, states| flags(s, states),
            );
        }
        // Those not on this output, or not shown, still ask.
        self.protocols
            .asking
            .borrow_mut()
            .retain(|surface| surface.upgrade().is_ok_and(|surface| with_states(&surface, asks_for_presentation)));
        (feedback, asked.get())
    }

    /// Reports a frame of `output` as presented: at the given vblank (time and sequence number) if the hardware
    /// told, else now.
    pub fn presented(
        &self,
        output: &Output,
        mut feedback: OutputPresentationFeedback,
        vblank: Option<(Time<Monotonic>, u32)>,
    ) {
        let refresh = output
            .current_mode()
            .filter(|m| m.refresh > 0)
            .map(|m| Refresh::Fixed(Duration::from_nanos(1_000_000_000_000 / m.refresh as u64)))
            .unwrap_or(Refresh::Unknown);
        use wp_presentation_feedback::Kind;
        let (time, sequence, flags) = match vblank {
            Some((time, sequence)) => (time, sequence, Kind::Vsync | Kind::HwClock | Kind::HwCompletion),
            None => (self.protocols.clock.now(), 0, Kind::empty()),
        };
        feedback.presented(time, refresh, sequence as u64, flags);
    }
}

/// Whether the surface's last commit asked when it will be on the monitor (`wp_presentation.feedback`).
fn asks_for_presentation(states: &SurfaceData) -> bool {
    // `get` would give every surface such a state of its own.
    states.cached_state.has::<PresentationFeedbackCachedState>()
        && !states.cached_state.get::<PresentationFeedbackCachedState>().current().callbacks.is_empty()
}

/// How an active pointer constraint limits pointer motion.
pub enum ActiveConstraint {
    None,
    /// The pointer stays where it is; only relative motion reaches the client.
    Locked,
    /// The pointer stays within the surface (at `origin`), and within the region if there is one.
    Confined(WlSurface, Point<f64, Logical>, Option<smithay::wayland::compositor::RegionAttributes>),
}

impl PointerConstraintsHandler for Ri3 {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        self.protocols.any_constraints = true;
        if pointer.current_focus().is_some_and(|f| f.surface == *surface) {
            let under = self.surface_under(pointer.current_location());
            let _ = self.pointer_constraint(pointer, under.as_ref());
        }
    }

    fn cursor_position_hint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>, location: Point<f64, Logical>) {
        // A locked pointer reappears where the client says it is, e.g. at the crosshair of a game.
        let active = with_pointer_constraint(surface, pointer, |c| c.is_some_and(|c| c.is_active()));
        if !active {
            return;
        }
        let origin = self.surface_under(pointer.current_location()).filter(|(s, _)| s == surface).map(|(_, o)| o);
        if let Some(origin) = origin {
            pointer.set_location(origin + location);
        }
    }
}

impl XdgDialogHandler for Ri3 {
    fn dialog_hint_changed(&mut self, toplevel: ToplevelSurface, _hint: ToplevelDialogHint) {
        self.toplevel_dialog_changed(&toplevel);
    }
}

impl XdgSystemBellHandler for Ri3 {
    fn ring(&mut self, surface: Option<WlSurface>) {
        let Some(surface) = surface else { return };
        let root = crate::windows::root_surface(&surface);
        let root = match self.popups.find_popup(&root) {
            Some(popup) => smithay::desktop::find_popup_root_surface(&popup).unwrap_or(root),
            None => root,
        };
        let Some(con) = self.windows.find_by_surface(&root).and_then(|w| Windows::id_of(&w)).and_then(|id| self.tree.find_window(id))
        else {
            return;
        };
        if self.tree.focused(&self.tree.get(con).owner) != Some(con) {
            self.tree.update_window(con, |w| w.urgent = true);
            self.apply_layout();
        }
    }
}

impl PointerWarpHandler for Ri3 {
    fn warp_pointer(&mut self, surface: WlSurface, _pointer: WlPointer, pos: Point<f64, Logical>, serial: Serial) {
        let pointer = self.seat.get_pointer().unwrap();
        if pointer.last_enter() != Some(serial) {
            return;
        }
        // Where the surface is: under the pointer, or where it was when a button went down in it.
        let origin = match self.surface_under(pointer.current_location()) {
            Some((under, origin)) if under == surface => Some(origin),
            _ => pointer
                .grab_start_data()
                .and_then(|start| start.focus)
                .filter(|(focus, _)| focus.surface == surface)
                .map(|(_, origin)| origin),
        };
        let size = smithay::backend::renderer::utils::with_renderer_surface_state(&surface, |s| s.surface_size()).flatten();
        let (Some(origin), Some(size)) = (origin, size) else { return };
        if pos.x < 0.0 || pos.y < 0.0 || pos.x >= size.w as f64 || pos.y >= size.h as f64 {
            return;
        }
        let at = origin + pos;
        self.warp_pointer(at.x.floor() as i32, at.y.floor() as i32);
    }
}

impl Ri3 {
    /// Whether a window on `output` that can be seen says it shows video or a game (`content-type`).
    pub fn shows_moving_pictures(&self, output: &Output) -> bool {
        let layout = self.layouts.current();
        self.space.elements_on_output(output).any(|window| {
            let visible = Windows::id_of(window).and_then(|id| layout.placement(id)).is_some_and(|p| p.visible);
            visible
                && window.wl_surface().is_some_and(|surface| {
                    with_states(&surface, |states| {
                        let mut cached = states.cached_state.get::<ContentTypeSurfaceCachedState>();
                        matches!(cached.current().content_type(), ContentType::Video | ContentType::Game)
                    })
                })
        })
    }
}
