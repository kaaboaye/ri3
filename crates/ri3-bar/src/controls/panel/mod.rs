//! The panel of the controls on the screen: a popup of the bar that holds the keyboard and the pointer, like the tray's
//! menus ([`crate::popup`]), so a click anywhere else closes it. What it says is in [`view`], where it goes in [`layout`].

pub mod draw;
pub mod layout;
pub mod view;

use ri3_ipc::MessageType;
use ri3_ipc::reply::{BarMode, BarPosition};
use smithay_client_toolkit::compositor::FrameCallbackData;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::Layer;
use smithay_client_toolkit::shell::xdg::XdgPositioner;
use smithay_client_toolkit::shell::xdg::popup::Popup;
use smithay_client_toolkit::shm::slot::SlotPool;
use wayland_client::Proxy;
use wayland_client::protocol::{wl_keyboard, wl_surface::WlSurface};
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, ConstraintAdjustment, Gravity};

use super::Entry;
use super::audio::Id;
use super::bluetooth::Answer;
use super::network::possible_password;
use super::pipewire::Command as Sound;
use super::system_bus::{Command as Bus, Session};
use crate::app::App;
use crate::wayland::Resolution;
use layout::{Hit, Layout, Spot, Stop, Way};
use view::{Action, Field, Leave, Part, Purpose, Row, Section, Tail, Ui};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const LEFT_BUTTON: u32 = 0x110;
/// One press of an arrow key on a slider.
const KEY_STEP: f32 = 0.05;
/// A wheel notch in Wayland's units.
const NOTCH: f64 = 15.0;

pub struct Panel {
    /// The i3 name of the output whose bar it belongs to.
    pub output: String,
    /// The symbol it was opened with.
    pub entry: Option<Entry>,
    /// Its bar is above fullscreen windows while it is open.
    raised: bool,
    popup: Popup,
    resolution: Resolution,
    /// Its own memory, given back when it closes.
    pool: SlotPool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    rows: Vec<Row>,
    layout: Layout,
    /// From the last configure.
    size: Option<(i32, i32)>,
    scroll: i32,
    /// In the popup's coordinates.
    pointer: Option<(f64, f64)>,
    /// The row the keyboard is on and its button, by their keys: rows come and go.
    focus: Option<(String, Option<String>)>,
    /// The slider that follows the pointer: whose it is, and where it was when the button went down.
    drag: Option<(Id, String)>,
    pressed: Option<(String, Spot)>,
    wheel: f64,
    /// A picture is on its way to the screen; the next one waits for it.
    frame: bool,
    dirty: bool,
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(keyboard) = self.keyboard.take().filter(|k| k.version() >= 3) {
            keyboard.release();
        }
    }
}

impl Panel {
    pub fn is(&self, popup: &Popup) -> bool {
        self.popup == *popup
    }

    fn surface(&self) -> &WlSurface {
        self.popup.wl_surface()
    }

    pub fn waits_for_frame(&self) -> bool {
        self.frame
    }

    /// Whose slider the pointer holds.
    pub fn dragged(&self) -> Option<Id> {
        self.drag.as_ref().map(|(id, _)| *id)
    }

    fn hit(&self) -> Option<Hit> {
        let (x, y) = self.pointer?;
        self.layout.hit(&self.rows, x as i32, y as i32 + self.scroll)
    }

    /// Where the keyboard is now.
    fn stop(&self) -> Option<Stop> {
        let (key, button) = self.focus.as_ref()?;
        let row = self.rows.iter().position(|r| r.key == *key)?;
        let button = match (&self.rows[row].part, button) {
            (Part::Buttons(buttons), Some(key)) => Some(buttons.iter().position(|b| b.key == *key).unwrap_or(0)),
            _ => None,
        };
        Some(Stop { row, button })
    }

    fn focus_on(&mut self, stop: Option<Stop>) {
        self.focus = stop.and_then(|stop| {
            let row = self.rows.get(stop.row)?;
            let button = match &row.part {
                Part::Buttons(buttons) => buttons.get(stop.button?).map(|b| b.key.clone()),
                _ => None,
            };
            Some((row.key.clone(), button))
        });
    }

    fn tails(&self, row: usize) -> &[Tail] {
        match self.rows.get(row).map(|r| &r.part) {
            Some(Part::Heading { tail, .. } | Part::Field { tail, .. }) => tail,
            Some(Part::Item(item)) => &item.tail,
            _ => &[],
        }
    }

    /// What a click there does.
    fn action_at(&self, hit: Hit) -> Option<Action> {
        let part = &self.rows.get(hit.row)?.part;
        let of_row = || match part {
            Part::Item(item) => item.action.clone().or_else(|| item.tail.is_empty().then(|| item.toggle.clone()).flatten()),
            Part::Heading { action, .. } => action.clone(),
            _ => None,
        };
        match (hit.spot, part) {
            (Spot::Tail(i), Part::Buttons(buttons)) => buttons.get(i).map(|b| b.action.clone()),
            (Spot::Tail(i), _) => match self.tails(hit.row).get(i)? {
                Tail::Switch(_, action) | Tail::Chip(_, action) | Tail::Button { action, .. } | Tail::Icon(_, action) => Some(action.clone()),
                Tail::Text(_) | Tail::Arrow(_) => of_row(),
            },
            (Spot::Icon, Part::Item(item)) if item.icon_action.is_some() => item.icon_action.clone(),
            (Spot::Row | Spot::Icon, _) => of_row(),
            (Spot::Slider, _) => None,
        }
    }
}

impl App {
    // ----- opening and closing -----

    /// Opens the panel at the bar of `output` (the focused one without a name), with a section folded out. Opened with the
    /// keyboard, the keyboard starts on the output in use.
    pub fn open_panel(&mut self, output: Option<&str>, entry: Option<Entry>, section: Option<Section>, keyboard: bool) {
        self.close_panel();
        self.drop_menu();
        if !self.controls.enabled {
            return;
        }
        let focused = self.workspaces.iter().find(|w| w.focused).map(|w| w.output.as_str());
        let has_bar = |name: &&str| self.wl.bars.iter().any(|b| b.output == *name);
        let output = output.or(focused).filter(has_bar).or(self.wl.bars.first().map(|b| b.output.as_str()));
        let Some(output) = output.map(ToString::to_string) else { return };
        // What was refused the last time comes first.
        let section = if self.controls.ui.refused.is_some_and(|r| r != super::tailscale::Refusal::Cancelled) {
            Some(Section::Tailscale)
        } else {
            section
        };
        let keep = std::mem::take(&mut self.controls.ui);
        self.controls.ui = Ui { open: section, refused: keep.refused, asking: keep.asking, message: keep.message, ..Ui::default() };
        self.controls.ui.follow(&self.controls.model);
        if let Err(err) = self.try_open_panel(output, entry, keyboard) {
            eprintln!("ri3-bar: cannot open the controls: {err}");
            return self.close_panel();
        }
        self.watch_services(true);
        if keyboard && let Some(panel) = &mut self.controls.panel {
            let chosen = |r: &Row| matches!(&r.part, Part::Item(item) if item.chosen);
            let row = panel.rows.iter().position(chosen).map(|row| Stop { row, button: None });
            panel.focus_on(row.or_else(|| layout::step(&panel.rows, None, Way::Down)));
        }
        // Its symbol looks pressed.
        self.redraw();
    }

    /// `raised`: a fullscreen window may hide the bar, so that it has to come to the front with its panel.
    fn try_open_panel(&mut self, output: String, entry: Option<Entry>, raised: bool) -> Result<()> {
        let bar = self.wl.bars.iter().find(|b| b.output == output).ok_or("the bar is gone")?;
        let fonts = self.controls.fonts.as_ref().ok_or("no fonts")?;
        let (wm_base, seat) = (self.wl.wm_base.as_ref().ok_or("no popups")?, self.wl.seat.as_ref().ok_or("no seat")?);
        let scale = bar.resolution.scale;
        fonts.set_scale(scale);
        let rows = view::rows(&self.controls.model, &self.controls.ui);
        let layout = layout::layout(&rows, fonts.normal.height, fonts);
        let positioner = self.panel_positioner(&output, &layout)?;
        if raised {
            bar.layer.set_layer(Layer::Overlay);
            bar.layer.commit();
        }
        // In the order the protocol wants: the parent, then the grab, then the first commit.
        let surface = self.wl.compositor.create_surface(&self.wl.qh);
        let popup = Popup::from_surface(None, &positioner, &self.wl.qh, surface, wm_base)?;
        bar.layer.get_popup(popup.xdg_popup());
        popup.xdg_popup().grab(seat, self.tray.serial);
        let resolution = self.wl.resolution(popup.wl_surface(), scale);
        popup.wl_surface().commit();
        let seat = seat.clone();
        let keyboard = self.wl.seats.get_keyboard(&self.wl.qh, &seat, None).ok();
        self.clipboard.listen(&self.wl.qh, Some(&seat));
        self.controls.panel = Some(Panel {
            output,
            entry,
            raised,
            popup,
            resolution,
            pool: SlotPool::new(4096, &self.wl.shm)?,
            keyboard,
            rows,
            layout,
            size: None,
            scroll: 0,
            pointer: None,
            focus: None,
            drag: None,
            pressed: None,
            wheel: 0.0,
            frame: false,
            dirty: false,
        });
        Ok(())
    }

    /// At the right end of the bar, above or below it.
    fn panel_positioner(&self, output: &str, layout: &Layout) -> Result<XdgPositioner> {
        let wm_base = self.wl.wm_base.as_ref().ok_or("no popups")?;
        let bar = self.wl.bars.iter().find(|b| b.output == output).ok_or("the bar is gone")?;
        let width = bar.size.map_or(bar.rect.width, |(width, _)| width).max(1);
        let positioner = XdgPositioner::new(wm_base)?;
        positioner.set_size(layout.width, layout.height);
        positioner.set_anchor_rect(0, 0, width, self.bar_height.max(1));
        if self.config.position == BarPosition::Top {
            positioner.set_anchor(Anchor::BottomRight);
            positioner.set_gravity(Gravity::BottomLeft);
        } else {
            positioner.set_anchor(Anchor::TopRight);
            positioner.set_gravity(Gravity::TopLeft);
        }
        positioner.set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::ResizeY);
        Ok(positioner)
    }

    pub fn close_panel(&mut self) {
        if self.controls.panel.is_some() {
            self.forget_panel();
            // A bar in `hide` mode may have stayed only for it.
            self.update_surfaces();
            self.redraw();
        }
    }

    /// Takes the panel off the screen and ends what was only done for it.
    pub fn forget_panel(&mut self) {
        let Some(panel) = self.controls.panel.take() else { return };
        let bar = self.wl.bars.iter().find(|b| b.output == panel.output);
        if let Some(bar) = bar.filter(|_| panel.raised && self.config.mode != BarMode::Hide) {
            bar.layer.set_layer(Layer::Top);
            bar.layer.commit();
        }
        // The popup before anything else of it.
        drop(panel);
        self.controls.flush_volumes();
        self.clipboard.listen(&self.wl.qh, None);
        self.watch_services(false);
        let ui = &mut self.controls.ui;
        // They were seen now.
        *ui = Ui { asking: ui.asking, ..Ui::default() };
    }

    // ----- drawing -----

    /// Rows for the new state; drawn with the next frame.
    pub fn refresh_panel(&mut self) {
        let (Some(panel), Some(fonts)) = (&mut self.controls.panel, &self.controls.fonts) else { return };
        fonts.set_scale(panel.resolution.scale);
        let rows = view::rows(&self.controls.model, &self.controls.ui);
        if rows == panel.rows {
            return;
        }
        let layout = layout::layout(&rows, fonts.normal.height, fonts);
        let resized = (layout.width, layout.height) != (panel.layout.width, panel.layout.height);
        (panel.rows, panel.layout) = (rows, layout);
        if let Some((_, height)) = panel.size {
            panel.scroll = panel.layout.clamp_scroll(panel.scroll, height);
        }
        if !resized || panel.popup.xdg_popup().version() < 3 {
            return self.panel_dirty();
        }
        // Drawn when the compositor has answered.
        let panel = self.controls.panel.as_ref().expect("it is open");
        match self.panel_positioner(&panel.output, &panel.layout) {
            Ok(positioner) => panel.popup.reposition(&positioner, 0),
            Err(err) => eprintln!("ri3-bar: cannot resize the controls: {err}"),
        }
    }

    pub fn panel_configured(&mut self, width: i32, height: i32) {
        let Some(panel) = &mut self.controls.panel else { return };
        panel.size = Some((width.max(1), height.max(1)));
        panel.scroll = panel.layout.clamp_scroll(panel.scroll, height);
        // At its new size at once: the compositor shows it there from now on.
        self.draw_panel();
    }

    fn panel_dirty(&mut self) {
        let Some(panel) = &mut self.controls.panel else { return };
        panel.dirty = true;
        if !panel.frame {
            self.draw_panel();
        }
    }

    /// The last picture is on the screen.
    pub fn panel_frame(&mut self, surface: &WlSurface) {
        let Some(panel) = self.controls.panel.as_mut().filter(|p| p.surface() == surface) else { return };
        panel.frame = false;
        if panel.dirty {
            self.draw_panel();
        }
        self.controls.flush_volumes();
    }

    /// The compositor draws the panel at another scale now. Returns whether the surface is the panel's.
    pub fn set_panel_scale(&mut self, surface: &WlSurface, scale: f64) -> bool {
        let Some(panel) = self.controls.panel.as_mut().filter(|p| p.surface() == surface) else { return false };
        if std::mem::replace(&mut panel.resolution.scale, scale) != scale {
            self.panel_dirty();
        }
        true
    }

    fn draw_panel(&mut self) {
        let Some(output) = self.controls.panel.as_ref().map(|p| p.output.clone()) else { return };
        let palette = self.palette(&output);
        let (Some(panel), Some(fonts)) = (&mut self.controls.panel, &self.controls.fonts) else { return };
        let Some((width, height)) = panel.size else { return };
        fonts.set_scale(panel.resolution.scale);
        let hover = panel.hit().filter(|_| panel.drag.is_none()).map(|hit| {
            (hit.row, if let Spot::Tail(i) = hit.spot { Some(i) } else { None })
        });
        let image = draw::draw(&draw::Scene {
            rows: &panel.rows,
            layout: &panel.layout,
            width,
            height,
            scroll: panel.scroll,
            hover,
            focus: panel.stop(),
            scale: panel.resolution.scale,
            palette,
            fonts,
            icons: &self.controls.icons,
        });
        let surface = panel.popup.wl_surface();
        let shown = image
            .map_err(Into::into)
            .and_then(|mut image| panel.resolution.attach(&mut panel.pool, surface, (width, height), &mut image));
        match shown {
            Ok(()) => {
                surface.frame(&self.wl.qh, FrameCallbackData(surface.clone()));
                surface.commit();
                (panel.frame, panel.dirty) = (true, false);
            }
            Err(err) => eprintln!("ri3-bar: drawing the controls failed: {err}"),
        }
    }

    // ----- the pointer -----

    /// Pointer events on the panel. Returns whether they were.
    pub fn panel_pointer(&mut self, event: &PointerEvent) -> bool {
        let Some(panel) = self.controls.panel.as_mut().filter(|p| *p.surface() == event.surface) else { return false };
        let before = panel.hit();
        match event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                panel.pointer = Some(event.position);
                if panel.drag.is_some() {
                    self.drag_slider();
                } else if panel.hit() != before {
                    self.panel_dirty();
                }
            }
            PointerEventKind::Leave { .. } => {
                // A drag goes on outside.
                if panel.drag.is_none() {
                    panel.pointer = None;
                    self.panel_dirty();
                }
            }
            PointerEventKind::Press { button: LEFT_BUTTON, serial, .. } => {
                panel.pointer = Some(event.position);
                let hit = panel.hit();
                let key = hit.and_then(|h| panel.rows.get(h.row)).map(|r| r.key.clone());
                let slider = hit.filter(|h| h.spot == Spot::Slider).and_then(|h| match &panel.rows[h.row].part {
                    Part::Item(item) => item.slider.as_ref().map(|s| s.id),
                    _ => None,
                });
                panel.pressed = hit.zip(key.clone()).map(|(hit, key)| (key, hit.spot));
                panel.drag = slider.zip(key);
                panel.focus = None;
                self.tray.serial = serial;
                if slider.is_some() {
                    self.drag_slider();
                } else {
                    self.panel_dirty();
                }
            }
            PointerEventKind::Release { button: LEFT_BUTTON, .. } => {
                let pressed = panel.pressed.take();
                if panel.drag.take().is_some() {
                    self.controls.flush_volumes();
                    self.panel_dirty();
                    return true;
                }
                // Only where it was pressed, and not for the click that opened the panel.
                let hit = panel.hit().filter(|h| pressed == Some((panel.rows[h.row].key.clone(), h.spot)));
                if let Some(action) = hit.and_then(|h| panel.action_at(h)) {
                    self.panel_action(action);
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                panel.wheel += if vertical.value120 != 0 { f64::from(vertical.value120) / 120.0 * NOTCH } else { vertical.absolute };
                let on_slider = before.filter(|h| h.spot == Spot::Slider).and_then(|h| match &panel.rows[h.row].part {
                    Part::Item(item) => item.slider.as_ref().map(|s| s.id),
                    _ => None,
                });
                if let Some(id) = on_slider {
                    let notches = (panel.wheel / NOTCH).trunc();
                    panel.wheel -= notches * NOTCH;
                    for _ in 0..notches.abs() as u32 {
                        self.turn_volume(id, notches < 0.0);
                    }
                } else if let Some((_, height)) = panel.size {
                    let scroll = panel.layout.clamp_scroll(panel.scroll + panel.wheel as i32 * 2, height);
                    panel.wheel = 0.0;
                    if std::mem::replace(&mut panel.scroll, scroll) != scroll {
                        self.panel_dirty();
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn drag_slider(&mut self) {
        let Some(panel) = &self.controls.panel else { return };
        let (Some((id, key)), Some((x, _))) = (&panel.drag, panel.pointer) else { return };
        let row = panel.rows.iter().position(|r| r.key == *key);
        let (id, volume) = (*id, row.and_then(|row| panel.layout.volume_at(row, x)));
        if let Some(volume) = volume.filter(|v| self.controls.volume(id) != Some(*v)) {
            self.set_volume(id, volume);
        }
    }

    // ----- the keyboard -----

    /// A key for the panel. Returns whether it is open.
    pub fn panel_key(&mut self, event: &KeyEvent, ctrl: bool) -> bool {
        if self.controls.panel.is_none() {
            return false;
        }
        if self.controls.ui.field.is_some() && self.field_key(event, ctrl) {
            return true;
        }
        let Some(panel) = &mut self.controls.panel else { return true };
        let stop = panel.stop();
        let item = stop.and_then(|s| match &panel.rows[s.row].part {
            Part::Item(item) => Some(item.clone()),
            _ => None,
        });
        let slider = item.as_ref().and_then(|i| i.slider.as_ref()).map(|s| (s.id, s.volume));
        let way = match event.keysym {
            Keysym::Up | Keysym::KP_Up | Keysym::ISO_Left_Tab | Keysym::k => Way::Up,
            Keysym::Down | Keysym::KP_Down | Keysym::Tab | Keysym::j => Way::Down,
            Keysym::Left | Keysym::KP_Left | Keysym::h => Way::Left,
            Keysym::Right | Keysym::KP_Right | Keysym::l => Way::Right,
            Keysym::Escape => {
                match self.controls.ui.open {
                    // What was opened with the mouse closes at once.
                    Some(_) if stop.is_some() => self.fold(None),
                    _ => self.close_panel(),
                }
                return true;
            }
            Keysym::Return | Keysym::KP_Enter => {
                let action = stop.and_then(|s| panel.action_at(Hit { row: s.row, spot: s.button.map_or(Spot::Row, Spot::Tail) }));
                if let Some(action) = action {
                    self.panel_action(action);
                }
                return true;
            }
            Keysym::space | Keysym::m => {
                let action = match stop.map(|s| (&panel.rows[s.row].part, s)) {
                    Some((Part::Item(item), _)) => item.toggle.clone().or_else(|| item.action.clone()),
                    Some((Part::Heading { toggle, .. }, _)) => toggle.clone(),
                    Some((Part::Buttons(_), Stop { row, button: Some(i) })) => panel.action_at(Hit { row, spot: Spot::Tail(i) }),
                    _ => None,
                };
                if let Some(action) = action {
                    self.panel_action(action);
                }
                return true;
            }
            _ => return true,
        };
        if let (Some((id, volume)), Way::Left | Way::Right) = (slider, way) {
            let step = if way == Way::Left { -KEY_STEP } else { KEY_STEP };
            let next = ((volume + step) / KEY_STEP).round() * KEY_STEP;
            self.set_volume(id, if step > 0.0 { next.min(volume.max(1.0)) } else { next.max(0.0) });
            return true;
        }
        // Right opens what can be folded out, left closes it.
        if let (Some(Action::Fold(section)), Way::Left | Way::Right) = (item.as_ref().and_then(|i| i.action.clone()), way) {
            let open = self.controls.ui.open.as_ref() == Some(&section);
            if open == (way == Way::Left) {
                self.panel_action(Action::Fold(section));
            }
            return true;
        }
        let next = layout::step(&panel.rows, stop, way);
        panel.focus_on(next);
        if let (Some(next), Some((_, height))) = (next, panel.size) {
            panel.scroll = panel.layout.scroll_to(next.row, height, panel.scroll);
        }
        self.panel_dirty();
        true
    }

    /// A key while a text field is open. Returns whether it was for it.
    fn field_key(&mut self, event: &KeyEvent, ctrl: bool) -> bool {
        let Some(field) = &mut self.controls.ui.field else { return false };
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.panel_action(Action::Submit),
            Keysym::Escape => self.panel_action(Action::CancelField),
            Keysym::BackSpace => {
                field.text.pop();
            }
            Keysym::u | Keysym::U if ctrl => field.text.clear(),
            Keysym::v | Keysym::V if ctrl => self.paste(),
            Keysym::Up | Keysym::Down | Keysym::Tab | Keysym::ISO_Left_Tab => return false,
            _ if ctrl => {}
            _ => {
                let typed = event.utf8.clone().unwrap_or_default();
                self.pasted(&typed);
            }
        }
        self.refresh_panel();
        true
    }

    /// Text for the field: typed or from the clipboard.
    pub fn pasted(&mut self, text: &str) {
        let Some(field) = &mut self.controls.ui.field else { return };
        let digits = matches!(field.purpose, Purpose::Pin { digits: true });
        // One line, as it is.
        let text = text.lines().next().unwrap_or("");
        field.text.extend(text.chars().filter(|c| !c.is_control() && (!digits || c.is_ascii_digit())));
        self.refresh_panel();
    }

    // ----- what it does -----

    fn fold(&mut self, section: Option<Section>) {
        let ui = &mut self.controls.ui;
        let was_pairing = ui.open == Some(Section::Pairing);
        ui.open = section;
        ui.leaving = None;
        ui.copied = false;
        ui.all_networks = false;
        ui.field.take_if(|f| matches!(f.purpose, Purpose::WifiPassword(_)));
        let pairing = ui.open == Some(Section::Pairing);
        if pairing != was_pairing {
            self.controls.send_bus(Bus::Discover(pairing));
        }
        self.refresh_panel();
    }

    fn panel_action(&mut self, action: Action) {
        if !matches!(action, Action::Leave(_)) {
            self.controls.ui.leaving = None;
        }
        match action {
            Action::Sound(command) => {
                // A default output that is muted or silent stays so: it may be the reason to choose it.
                self.controls.send_sound(command);
            }
            Action::Unmute(outputs) => outputs.into_iter().for_each(|id| self.controls.send_sound(Sound::Mute(id, false))),
            Action::Bus(command) => self.controls.send_bus(command),
            Action::Tailscale(change) => self.change_tailscale(change),
            Action::Ri3(command) => self.ipc.command(command),
            Action::StopCast(id) => {
                let request = serde_json::json!({ "action": "stop", "cast": id }).to_string();
                if let Err(err) = self.ipc.request(MessageType::Ri3ScreenCast, request.as_bytes()) {
                    eprintln!("ri3-bar: cannot stop sharing: {err}");
                }
            }
            Action::Fold(section) => {
                let open = self.controls.ui.open.as_ref() == Some(&section);
                self.fold((!open).then_some(section));
            }
            Action::Password(ssid) => {
                let purpose = Purpose::WifiPassword(ssid);
                let ui = &mut self.controls.ui;
                ui.field = match ui.field.take() {
                    Some(field) if field.purpose == purpose => None,
                    _ => Some(Field { purpose, text: String::new(), shown: false }),
                };
            }
            Action::ShowPassword => {
                if let Some(field) = &mut self.controls.ui.field {
                    field.shown = !field.shown;
                }
            }
            Action::Submit => self.submit(),
            Action::CancelField => {
                if let Some(Field { purpose: Purpose::Pin { .. }, .. }) = self.controls.ui.field.take() {
                    self.controls.send_bus(Bus::Answer(Answer::No));
                }
            }
            Action::AllNetworks => self.controls.ui.all_networks = true,
            Action::Copy(text) => self.controls.ui.copied = self.clipboard.copy(&self.wl.qh, self.tray.serial, text),
            Action::Browse(uri) => {
                self.close_panel();
                if let Err(err) = std::process::Command::new("xdg-open").arg(uri).spawn() {
                    eprintln!("ri3-bar: cannot run xdg-open: {err}");
                }
            }
            Action::Session(what) => {
                self.close_panel();
                if what == Session::Lock { self.lock_screen() } else { self.controls.send_bus(Bus::Session(what)) }
            }
            Action::Leave(leave) => {
                if self.controls.ui.leaving.replace(leave) == Some(leave) {
                    self.close_panel();
                    match leave {
                        Leave::LogOut => self.ipc.command("exit"),
                        Leave::Restart => self.controls.send_bus(Bus::Session(Session::Restart)),
                        Leave::PowerOff => self.controls.send_bus(Bus::Session(Session::PowerOff)),
                    }
                }
            }
        }
        self.refresh_panel();
    }

    fn submit(&mut self) {
        let Some(field) = self.controls.ui.field.take() else { return };
        match &field.purpose {
            Purpose::WifiPassword(ssid) if possible_password(&field.text) => {
                self.controls.send_bus(Bus::Connect { ssid: ssid.clone(), password: Some(field.text) });
            }
            Purpose::Pin { .. } if !field.text.is_empty() => self.controls.send_bus(Bus::Answer(Answer::Pin(field.text))),
            // Not yet: it stays as it is.
            _ => self.controls.ui.field = Some(field),
        }
    }
}
