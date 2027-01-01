//! The tray on the bar: which output has it, its icons, and what clicks on them do.

use pangocairo::cairo::ImageSurface;
use ri3_ipc::reply;
use smithay_client_toolkit::reexports::calloop::RegistrationToken;
use smithay_client_toolkit::reexports::calloop::channel;

use crate::app::App;
use crate::draw;
use crate::layout::{self, Hit};
use crate::tray::item::Look;
use crate::tray::{Click, Command, Event, ItemId, Tray};

/// An item as the bar shows it.
pub struct TrayItem {
    pub id: ItemId,
    /// What the application calls it; icons are ordered by it, like i3bar orders them by window class.
    name: String,
    icon: Option<ImageSurface>,
    opens_menu: bool,
}

#[derive(Default)]
pub struct TrayIcons {
    /// Runs while the bar shows a tray.
    tray: Option<Tray>,
    source: Option<RegistrationToken>,
    look: Option<Look>,
    items: Vec<TrayItem>,
    /// Of the last press on the bar, which a menu needs to take over the input.
    pub serial: u32,
    /// The item clicked last: a menu that comes for another one is too late.
    clicked: Option<ItemId>,
}

impl TrayIcons {
    pub fn icons(&self) -> Vec<Option<&ImageSurface>> {
        self.items.iter().map(|i| i.icon.as_ref()).collect()
    }

    pub fn position(&self, item: ItemId) -> Option<usize> {
        self.items.iter().position(|i| i.id == item)
    }

    pub fn send(&self, command: Command) {
        if let Some(tray) = &self.tray {
            tray.send(command);
        }
    }
}

/// The output that has the tray, i3bar's `get_tray_output`: the first available one that `tray_output` lists, or
/// the bar's first output without any `tray_output`. `outputs` are the ones the bar is on.
fn choose_output<'a>(wanted: &[String], outputs: &[&'a reply::Output]) -> Option<&'a str> {
    if wanted.is_empty() {
        return outputs.first().map(|o| o.name.as_str());
    }
    if wanted[0].eq_ignore_ascii_case("none") {
        return None;
    }
    let is = |o: &reply::Output, name: &str| {
        o.name.eq_ignore_ascii_case(name) || (name.eq_ignore_ascii_case("primary") && o.primary)
    };
    wanted.iter().find_map(|name| outputs.iter().find(|o| is(o, name))).map(|o| o.name.as_str())
}

impl App {
    pub fn tray_output(&self) -> Option<&str> {
        let outputs: Vec<&reply::Output> = self.outputs.iter().filter(|o| o.active && self.on_output(o)).collect();
        choose_output(&self.config.tray_outputs, &outputs)
    }

    pub fn tray_icon_size(&self) -> i32 {
        layout::tray_icon_size(self.bar_height, self.config.tray_padding as i32)
    }

    /// Starts or stops the tray to match the config, and loads the icons again when their size or color changes.
    pub fn update_tray(&mut self) {
        let Some(output) = self.tray_output() else {
            if self.tray.tray.take().is_some() {
                self.drop_menu();
                self.tray.items.clear();
                self.tray.look = None;
                if let Some(source) = self.tray.source.take() {
                    self.loop_handle.remove(source);
                }
            }
            return;
        };
        let scale = self.wl.bars.iter().find(|b| b.output == output).map_or(1.0, |b| b.resolution.scale);
        let pixels = |size| draw::physical_size(size, size, scale).0 as u32;
        let look = Look {
            size: pixels(self.tray_icon_size()),
            menu_size: pixels(self.font.height),
            color: self.colors.bar_fg.bytes(),
        };
        if self.tray.look.replace(look) == Some(look) {
            return;
        }
        if self.tray.tray.is_some() {
            return self.tray.send(Command::Look(look));
        }
        match Tray::start(look) {
            Ok((tray, events)) => {
                self.tray.tray = Some(tray);
                let source = self.loop_handle.insert_source(events, |event, _, app| match event {
                    channel::Event::Msg(event) => app.tray_event(event),
                    // The session bus is gone, or there never was one.
                    channel::Event::Closed => {
                        app.drop_menu();
                        app.tray.items.clear();
                        app.redraw();
                    }
                });
                self.tray.source = source.ok();
            }
            Err(err) => eprintln!("ri3-bar: no tray: {err}"),
        }
    }

    fn tray_event(&mut self, event: Event) {
        match event {
            Event::Item { id, name, icon, opens_menu } => {
                let item = TrayItem { id, name, icon: icon.and_then(draw::icon_surface), opens_menu };
                match self.tray.position(id) {
                    Some(i) => self.tray.items[i] = item,
                    None => self.tray.items.push(item),
                }
                self.tray.items.sort_by_cached_key(|i| (i.name.to_lowercase(), i.id));
            }
            Event::Gone(id) => {
                self.tray.items.retain(|i| i.id != id);
                if self.menu.as_ref().is_some_and(|m| m.item == id) {
                    self.close_menu();
                }
            }
            Event::Menu { item, root, opening } => {
                if opening && self.tray.clicked == Some(item) {
                    self.open_menu(item, root);
                } else if !opening {
                    self.update_menu(item, root);
                }
                return;
            }
            Event::MenuClosed(item) => {
                if self.menu.as_ref().is_some_and(|m| m.item == item) {
                    self.drop_menu();
                }
                return;
            }
        }
        self.redraw();
    }

    /// A press of X11 `button` on the tray icon `index` of bar number `bar`.
    pub fn tray_click(&mut self, bar: usize, index: usize, button: u32, (x, y): (i32, i32)) {
        let Some(item) = self.tray.items.get(index) else { return };
        let (id, opens_menu) = (item.id, item.opens_menu);
        let rect = self.wl.bars[bar].rect;
        let top = if self.config.position == reply::BarPosition::Top { 0 } else { rect.height - self.bar_height };
        let at = (rect.x + x, rect.y + top + y);
        self.tray.clicked = Some(id);
        // Like other trays and unlike some KDE applications, scrolling down is positive.
        let scroll = |delta, vertical| Command::Scroll { item: id, delta, vertical };
        self.tray.send(match button {
            1 if opens_menu => Command::OpenMenu { item: id, at },
            1 => Command::Click { item: id, click: Click::Activate, at },
            2 => Command::Click { item: id, click: Click::SecondaryActivate, at },
            3 => Command::OpenMenu { item: id, at },
            4 => scroll(-1, true),
            5 => scroll(1, true),
            6 => scroll(-1, false),
            7 => scroll(1, false),
            _ => return,
        });
    }

    /// A press on bar number `bar` while a menu or the controls' panel is open closes it. Returns whether that is all it
    /// does: a press on its own icon.
    pub fn press_closes_menu(&mut self, bar: usize, x: f64) -> bool {
        let hit = self.wl.bars[bar].layout.hit(x as i32);
        if let Some(panel) = &self.controls.panel {
            let bar = &self.wl.bars[bar];
            let own = panel.output == bar.output
                && matches!(hit, Hit::Control(i) if panel.entry.is_none() || bar.symbols.get(i).map(|s| s.entry) == panel.entry);
            self.close_panel();
            return own;
        }
        let Some(item) = self.menu.as_ref().map(|m| m.item) else { return false };
        self.close_menu();
        matches!(hit, Hit::Tray(i) if self.tray.position(item) == Some(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_output_with_the_tray() {
        let output = |name: &str, primary| reply::Output { name: name.into(), active: true, primary, ..Default::default() };
        let (dp1, dp2) = (output("DP-1", false), output("DP-2", true));
        let outputs = [&dp1, &dp2];
        let choose = |wanted: &[&str]| choose_output(&wanted.iter().map(|w| w.to_string()).collect::<Vec<_>>(), &outputs);
        assert_eq!(choose(&[]), Some("DP-1"));
        assert_eq!(choose(&["none"]), None);
        assert_eq!(choose(&["primary"]), Some("DP-2"));
        assert_eq!(choose(&["HDMI-A-1", "dp-1", "primary"]), Some("DP-1"));
        assert_eq!(choose(&["HDMI-A-1"]), None);
        assert_eq!(choose_output(&["primary".into()], &[&dp1]), None);
    }
}
