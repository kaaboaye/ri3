//! Tray menus on the screen: the menu and its open submenus are popups of the bar's surface that hold the keyboard
//! and the pointer, so a click anywhere else makes the compositor close them.

use std::time::Duration;

use ri3_ipc::reply::{BarMode, BarPosition};
use smithay_client_toolkit::reexports::calloop::RegistrationToken;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::xdg::XdgPositioner;
use smithay_client_toolkit::shell::xdg::popup::{Popup, PopupConfigure, PopupHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use wayland_client::protocol::{wl_keyboard, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, ConstraintAdjustment, Gravity};

use crate::app::App;
use crate::menu::{self, MenuLayout};
use crate::menu_draw;
use crate::tray::dbusmenu::Entry;
use crate::tray::{Command, ItemId};
use crate::wayland::Resolution;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// How long the pointer rests on an entry before its submenu opens, or another one closes. Long enough to move
/// to a submenu across other entries.
const HOVER_DELAY: Duration = Duration::from_millis(150);
/// BTN_LEFT, and BTN_RIGHT which chooses entries too, as in GTK.
const BUTTONS: [u32; 2] = [0x110, 0x111];

pub struct OpenMenu {
    pub item: ItemId,
    /// The i3 name of the output whose bar it belongs to.
    pub output: String,
    root: Entry,
    /// The menu and its open submenus, each opened from the one before.
    levels: Vec<Level>,
    /// The menu's own memory, given back when it closes.
    pool: SlotPool,
    /// Only there while the menu is.
    keyboard: Option<wl_keyboard::WlKeyboard>,
    /// A button went down in the menu: releasing it chooses an entry. Not so for the click that opened it.
    pressed: bool,
    hover: Option<RegistrationToken>,
    /// A submenu that opens once the application has sent its entries, and whether a key opened it.
    awaited: Option<(i32, bool)>,
}

struct Level {
    /// The entry it shows the entries of.
    id: i32,
    popup: Popup,
    resolution: Resolution,
    layout: MenuLayout,
    /// From the last configure.
    size: Option<(i32, i32)>,
    scroll: i32,
    selected: Option<usize>,
}

impl Drop for OpenMenu {
    fn drop(&mut self) {
        // A popup may only go after the ones opened from it.
        while self.levels.pop().is_some() {}
        if let Some(keyboard) = self.keyboard.take()
            && keyboard.version() >= 3
        {
            keyboard.release();
        }
    }
}

impl OpenMenu {
    fn entries(&self, level: usize) -> &[Entry] {
        self.root.find(self.levels[level].id).map_or(&[], |e| &e.entries)
    }

    fn selected(&self, level: usize) -> Option<&Entry> {
        self.entries(level).get(self.levels.get(level)?.selected?)
    }

    fn level_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.levels.iter().position(|l| l.popup.wl_surface() == surface)
    }
}

impl App {
    /// Shows the menu of a tray item next to its icon.
    pub fn open_menu(&mut self, item: ItemId, root: Entry) {
        self.drop_menu();
        if root.entries.is_empty() {
            return self.close_menu();
        }
        if let Err(err) = self.try_open_menu(item, root) {
            eprintln!("ri3-bar: cannot open the menu: {err}");
            self.close_menu();
        }
    }

    fn try_open_menu(&mut self, item: ItemId, root: Entry) -> Result<()> {
        let output = self.tray_output().ok_or("no output has the tray")?.to_string();
        let seat = self.wl.seat.as_ref().ok_or("no seat")?;
        let keyboard = self.wl.seats.get_keyboard(&self.wl.qh, seat, None).ok();
        self.menu = Some(OpenMenu {
            item,
            output,
            root,
            levels: Vec::new(),
            pool: SlotPool::new(4096, &self.wl.shm)?,
            keyboard,
            pressed: false,
            hover: None,
            awaited: None,
        });
        self.open_level(0)
    }

    /// Closes the menu and tells the application.
    pub fn close_menu(&mut self) {
        self.drop_menu();
        self.tray.send(Command::CloseMenu);
    }

    /// Takes the menu off the screen.
    pub fn drop_menu(&mut self) {
        self.cancel_hover();
        // A bar in `hide` mode may have stayed only for the menu.
        if self.menu.take().is_some() && self.config.mode == BarMode::Hide {
            self.update_surfaces();
        }
    }

    /// The application changed the open menu: keeps what is open and selected as far as it still exists.
    pub fn update_menu(&mut self, item: ItemId, root: Entry) {
        let Some(menu) = self.menu.as_mut().filter(|m| m.item == item) else { return };
        let selected: Vec<Option<i32>> = (0..menu.levels.len()).map(|l| menu.selected(l).map(|e| e.id)).collect();
        menu.root = root;
        for (i, selected) in selected.into_iter().enumerate() {
            if self.menu.as_ref().is_none_or(|m| m.entries(i).is_empty()) {
                return if i == 0 { self.close_menu() } else { self.close_levels(i) };
            }
            let Some(menu) = &mut self.menu else { return };
            self.font.set_scale(menu.levels[i].resolution.scale);
            let layout = menu::layout(menu.entries(i), self.font.height, &self.font);
            let row = selected.and_then(|id| menu.entries(i).iter().position(|e| e.id == id && e.selectable()));
            let level = &mut menu.levels[i];
            level.selected = row;
            let resized = (level.layout.width, level.layout.height) != (layout.width, layout.height);
            level.layout = layout;
            if resized && level.popup.xdg_popup().version() >= 3 {
                // Drawn when the compositor has answered.
                let level = &self.menu.as_ref().unwrap().levels[i];
                match self.positioner(i, level.id, &level.layout) {
                    Ok(positioner) => level.popup.reposition(&positioner, 0),
                    Err(err) => eprintln!("ri3-bar: cannot resize the menu: {err}"),
                }
            } else {
                self.draw_level(i);
            }
        }
        let Some(menu) = &self.menu else { return };
        let last = menu.levels.len() - 1;
        if let Some((id, from_keyboard)) = menu.awaited
            && menu.selected(last).is_some_and(|e| e.id == id)
        {
            self.open_submenu(last, from_keyboard, false);
        }
    }

    /// Where level `i`, showing the entries of `id`, goes: the menu at its icon, away from the screen's edge,
    /// submenus beside their entry.
    fn positioner(&self, i: usize, id: i32, layout: &MenuLayout) -> Result<XdgPositioner> {
        let (Some(wm_base), Some(menu)) = (&self.wl.wm_base, &self.menu) else { return Err("no popups".into()) };
        let positioner = XdgPositioner::new(wm_base)?;
        positioner.set_size(layout.width, layout.height);
        if i == 0 {
            let bar = self.wl.bars.iter().find(|b| b.output == menu.output).ok_or("the bar is gone")?;
            let tray = bar.layout.tray.as_ref().ok_or("the tray is gone")?;
            let icon = self.tray.position(menu.item).and_then(|i| tray.icons.get(i)).ok_or("the icon is gone")?;
            positioner.set_anchor_rect(*icon, 0, tray.size.max(1), self.bar_height.max(1));
            if self.config.position == BarPosition::Top {
                positioner.set_anchor(Anchor::BottomLeft);
                positioner.set_gravity(Gravity::BottomRight);
            } else {
                positioner.set_anchor(Anchor::TopLeft);
                positioner.set_gravity(Gravity::TopRight);
            }
            positioner.set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::ResizeY);
        } else {
            let parent = &menu.levels[i - 1];
            let row = menu.entries(i - 1).iter().position(|e| e.id == id).map(|row| parent.layout.rows[row]);
            let row = row.ok_or("the submenu's entry is gone")?;
            let (width, height) = parent.size.unwrap_or((parent.layout.width, parent.layout.height));
            // The first entry is level with the one it opens from.
            let top = (row.y - parent.scroll - menu::BORDER).clamp(0, height - 1);
            positioner.set_anchor_rect(0, top, width, row.height.min(height - top));
            positioner.set_anchor(Anchor::TopRight);
            positioner.set_gravity(Gravity::BottomRight);
            positioner.set_constraint_adjustment(
                ConstraintAdjustment::FlipX
                    | ConstraintAdjustment::SlideX
                    | ConstraintAdjustment::SlideY
                    | ConstraintAdjustment::ResizeY,
            );
        }
        Ok(positioner)
    }

    /// Opens the popup for the entries of `id`, from the last open level.
    fn open_level(&mut self, id: i32) -> Result<()> {
        let (Some(menu), Some(wm_base), Some(seat)) = (&self.menu, &self.wl.wm_base, &self.wl.seat) else {
            return Err("nothing to open a menu with".into());
        };
        let bar = self.wl.bars.iter().find(|b| b.output == menu.output).ok_or("the bar is gone")?;
        let parent = menu.levels.last();
        let scale = parent.map_or(bar.resolution.scale, |l| l.resolution.scale);
        self.font.set_scale(scale);
        let entries = menu.root.find(id).map_or(&[][..], |e| &e.entries);
        let layout = menu::layout(entries, self.font.height, &self.font);
        let positioner = self.positioner(menu.levels.len(), id, &layout)?;

        // In the order the protocol wants: the parent, then the grab, then the first commit.
        let surface = self.wl.compositor.create_surface(&self.wl.qh);
        let parent = parent.map(|l| l.popup.xdg_surface());
        let popup = Popup::from_surface(parent, &positioner, &self.wl.qh, surface, wm_base)?;
        if parent.is_none() {
            bar.layer.get_popup(popup.xdg_popup());
        }
        popup.xdg_popup().grab(seat, self.tray.serial);
        let resolution = self.wl.resolution(popup.wl_surface(), scale);
        popup.wl_surface().commit();
        let level = Level { id, popup, resolution, layout, size: None, scroll: 0, selected: None };
        self.menu.as_mut().unwrap().levels.push(level);
        Ok(())
    }

    /// Closes the submenus from level `from` on.
    fn close_levels(&mut self, from: usize) {
        let Some(menu) = &mut self.menu else { return };
        menu.awaited = None;
        while menu.levels.len() > from.max(1) {
            if let Some(level) = menu.levels.pop() {
                self.tray.send(Command::Submenu { id: level.id, shown: false });
            }
        }
    }

    /// Opens the submenu of the selected entry of `level`, if it has one, and closes other submenus. One opened
    /// with the keyboard starts with its first entry selected. `announce` tells the application, which may only
    /// then fill it.
    fn open_submenu(&mut self, level: usize, from_keyboard: bool, announce: bool) {
        let Some(menu) = &self.menu else { return };
        let entry = menu.selected(level).filter(|e| e.submenu).map(|e| (e.id, e.entries.is_empty()));
        if let (Some((id, _)), Some(open)) = (entry, menu.levels.get(level + 1))
            && open.id == id
        {
            return self.close_levels(level + 2);
        }
        self.close_levels(level + 1);
        let Some((id, empty)) = entry else { return };
        if announce {
            self.tray.send(Command::Submenu { id, shown: true });
        }
        if empty {
            self.menu.as_mut().unwrap().awaited = Some((id, from_keyboard));
            return;
        }
        if let Err(err) = self.open_level(id) {
            eprintln!("ri3-bar: cannot open the submenu: {err}");
        } else if from_keyboard && let Some(menu) = &self.menu {
            let first = menu::step(menu.entries(level + 1), None, true);
            self.select(level + 1, first, true);
        }
    }

    fn draw_level(&mut self, i: usize) {
        let Some(menu) = &mut self.menu else { return };
        let Some((width, height)) = menu.levels[i].size else { return };
        let level = &menu.levels[i];
        let focused = self.workspaces.iter().any(|w| w.focused && w.output == menu.output);
        self.font.set_scale(level.resolution.scale);
        let image = menu_draw::draw(&menu_draw::Scene {
            entries: menu.entries(i),
            layout: &level.layout,
            width,
            height,
            scroll: level.scroll,
            selected: level.selected,
            scale: level.resolution.scale,
            focused,
            colors: &self.colors,
            font: &self.font,
        });
        let level = &mut menu.levels[i];
        let surface = level.popup.wl_surface();
        let shown = image.map_err(Into::into).and_then(|mut image| {
            level.resolution.attach(&mut menu.pool, surface, (width, height), &mut image)
        });
        match shown {
            Ok(()) => surface.commit(),
            Err(err) => eprintln!("ri3-bar: drawing a menu failed: {err}"),
        }
    }

    /// The compositor draws one of the menu's popups at another scale now.
    pub fn set_menu_scale(&mut self, surface: &wl_surface::WlSurface, scale: f64) {
        let Some(menu) = &mut self.menu else { return };
        let Some(i) = menu.level_of(surface) else { return };
        if std::mem::replace(&mut menu.levels[i].resolution.scale, scale) != scale {
            self.draw_level(i);
        }
    }

    // ----- input -----

    /// Selects an entry of `level`. With the keyboard, `reveal` scrolls to it; entries under the pointer stay
    /// where they are.
    fn select(&mut self, level: usize, row: Option<usize>, reveal: bool) {
        let Some(menu) = &mut self.menu else { return };
        let l = &mut menu.levels[level];
        let scroll = match (row, l.size) {
            (Some(row), Some((_, height))) if reveal => l.layout.scroll_to(row, height, l.scroll),
            _ => l.scroll,
        };
        if (l.selected, l.scroll) != (row, scroll) {
            (l.selected, l.scroll) = (row, scroll);
            self.draw_level(level);
        }
    }

    /// Chooses the selected entry of `level`: opens its submenu or runs it and closes the menu.
    fn choose(&mut self, level: usize, from_keyboard: bool) {
        let Some(entry) = self.menu.as_ref().and_then(|m| m.selected(level)).filter(|e| e.selectable()) else { return };
        if !entry.submenu {
            self.tray.send(Command::Choose(entry.id));
            return self.close_menu();
        }
        self.cancel_hover();
        self.open_submenu(level, from_keyboard, true);
    }

    fn cancel_hover(&mut self) {
        if let Some(hover) = self.menu.as_mut().and_then(|m| m.hover.take()) {
            self.loop_handle.remove(hover);
        }
    }

    /// The pointer is at `y` in the popup of `level`.
    fn menu_hover(&mut self, level: usize, y: f64) {
        // Back in the submenus that are open: the entries they belong to stay selected.
        for parent in 0..level {
            let Some(menu) = &self.menu else { return };
            let open = menu.levels[parent + 1].id;
            let row = menu.entries(parent).iter().position(|e| e.id == open);
            self.select(parent, row, false);
        }
        let Some(menu) = &self.menu else { return };
        let l = &menu.levels[level];
        let entries = menu.entries(level);
        let row = l.layout.row_at(y as i32 + l.scroll).filter(|&r| entries.get(r).is_some_and(Entry::selectable));
        if row == l.selected && (level == 0 || menu.hover.is_none()) {
            return;
        }
        self.cancel_hover();
        self.select(level, row, false);
        let timer = Timer::from_duration(HOVER_DELAY);
        let hover = self.loop_handle.insert_source(timer, move |_, _, app| {
            if let Some(menu) = &mut app.menu {
                menu.hover = None;
                if level < menu.levels.len() {
                    app.open_submenu(level, false, true);
                }
            }
            TimeoutAction::Drop
        });
        if let Some(menu) = &mut self.menu {
            menu.hover = hover.ok();
        }
    }

    /// Pointer events on the menu's popups.
    pub fn menu_pointer(&mut self, event: &PointerEvent) {
        let Some(level) = self.menu.as_ref().and_then(|m| m.level_of(&event.surface)) else { return };
        let y = event.position.1;
        match event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => self.menu_hover(level, y),
            PointerEventKind::Leave { .. } => {
                // With a submenu open, the pointer is probably on its way there.
                if self.menu.as_ref().is_some_and(|m| m.levels.len() == level + 1) {
                    self.cancel_hover();
                    self.select(level, None, false);
                }
            }
            PointerEventKind::Press { button, serial, .. } => {
                self.tray.serial = serial;
                self.menu.as_mut().unwrap().pressed = BUTTONS.contains(&button);
            }
            PointerEventKind::Release { button, .. } => {
                if BUTTONS.contains(&button) && std::mem::take(&mut self.menu.as_mut().unwrap().pressed) {
                    self.menu_hover(level, y);
                    self.choose(level, false);
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                let l = &mut self.menu.as_mut().unwrap().levels[level];
                let Some((_, height)) = l.size else { return };
                let scroll = l.layout.clamp_scroll(l.scroll + vertical.absolute as i32, height);
                if std::mem::replace(&mut l.scroll, scroll) != scroll {
                    self.draw_level(level);
                    self.menu_hover(level, y);
                }
            }
        }
    }

    /// A key press in the menu, for the submenu opened last.
    fn menu_key(&mut self, key: Keysym) {
        let Some(menu) = &self.menu else { return };
        let Some(level) = menu.levels.len().checked_sub(1) else { return };
        let entries = menu.entries(level);
        let row = match key {
            Keysym::Down | Keysym::KP_Down | Keysym::Tab => menu::step(entries, menu.levels[level].selected, true),
            Keysym::Up | Keysym::KP_Up | Keysym::ISO_Left_Tab => menu::step(entries, menu.levels[level].selected, false),
            Keysym::Home | Keysym::KP_Home => menu::step(entries, None, true),
            Keysym::End | Keysym::KP_End => menu::step(entries, None, false),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => return self.choose(level, true),
            Keysym::Right | Keysym::KP_Right => {
                if menu.selected(level).is_some_and(|e| e.submenu) {
                    self.choose(level, true);
                }
                return;
            }
            Keysym::Left | Keysym::KP_Left => return self.close_levels(level),
            Keysym::Escape if level > 0 => return self.close_levels(level),
            Keysym::Escape => return self.close_menu(),
            _ => return,
        };
        self.cancel_hover();
        self.select(level, row, true);
    }
}

impl PopupHandler for App {
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup, configure: PopupConfigure) {
        if self.controls.panel.as_ref().is_some_and(|p| p.is(popup)) {
            return self.panel_configured(configure.width, configure.height);
        }
        let Some(menu) = &mut self.menu else { return };
        let Some(i) = menu.levels.iter().position(|l| &l.popup == popup) else { return };
        let level = &mut menu.levels[i];
        level.size = Some((configure.width.max(1), configure.height.max(1)));
        level.scroll = level.layout.clamp_scroll(level.scroll, configure.height);
        self.draw_level(i);
    }

    /// A click elsewhere, or another window got the focus.
    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        if self.controls.panel.as_ref().is_some_and(|p| p.is(popup)) {
            return self.close_panel();
        }
        if self.menu.as_ref().is_some_and(|m| m.levels.iter().any(|l| &l.popup == popup)) {
            self.close_menu();
        }
    }
}

impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, event: KeyEvent) {
        self.tray.serial = serial;
        if !self.panel_key(&event, self.controls.ctrl) {
            self.menu_key(event.keysym);
        }
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if !self.panel_key(&event, self.controls.ctrl) {
            self.menu_key(event.keysym);
        }
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.controls.ctrl = modifiers.ctrl;
    }
}
