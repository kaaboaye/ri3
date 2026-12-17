//! A small tray item with a menu for testing the bar's tray (`tests/e2e/tray.sh`). It registers with every
//! StatusNotifierWatcher that appears, prints what reaches it, one line per call, and follows commands on its
//! standard input, one per line:
//!
//!     tray_item ID COLOR
//!
//!     icon COLOR            another icon, a pixmap of one color (rrggbb)
//!     name NAME [PATH]      an icon by name instead, with an IconThemePath
//!     overlay COLOR         an emblem in the corner
//!     attention COLOR       what it shows with the status NeedsAttention
//!     status STATUS         Active, Passive or NeedsAttention
//!     label TEXT            renames the menu's first entry

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::pin::Pin;

use futures_core::Stream;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, ObjectPath, OwnedVariant, Variant, interface};

const ITEM: &str = "/StatusNotifierItem";
const MENU: &str = "/Menu";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn pixmaps(color: &str) -> Pixmaps {
    let channel = |i| u8::from_str_radix(color.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0);
    let pixel = [255, channel(0), channel(2), channel(4)];
    vec![(24, 24, pixel.repeat(24 * 24))]
}

#[derive(Default)]
struct Item {
    id: String,
    status: String,
    icon_name: String,
    icon_theme_path: String,
    icon: Pixmaps,
    overlay: Pixmaps,
    attention: Pixmaps,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    fn activate(&self, x: i32, y: i32) {
        say(&format!("activate {x},{y}"));
    }

    fn secondary_activate(&self, x: i32, y: i32) {
        say(&format!("secondary-activate {x},{y}"));
    }

    fn scroll(&self, delta: i32, orientation: &str) {
        say(&format!("scroll {delta} {orientation}"));
    }

    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        &self.id
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "Test item"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        &self.status
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        &self.icon_name
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> &str {
        &self.icon_theme_path
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixmaps {
        self.icon.clone()
    }

    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Pixmaps {
        self.overlay.clone()
    }

    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Pixmaps {
        self.attention.clone()
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'_> {
        ObjectPath::from_static_str_unchecked(MENU)
    }

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_status(emitter: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

/// `(ia{sv}av)`
type Node = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

fn variant<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    value.into().try_into_owned().expect("plain values convert")
}

fn node<const N: usize>(id: i32, properties: [(&str, OwnedVariant); N], children: Vec<Node>) -> Node {
    let properties = properties.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    (id, properties, children.into_iter().map(variant).collect())
}

struct Menu {
    first: String,
    /// The last submenu gets its entry only when it is about to be shown.
    filled: bool,
    revision: u32,
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(&self, _parent: i32, _depth: i32, _properties: Vec<String>) -> (u32, Node) {
        let label = |text: &str| ("label", variant(text));
        let toggle = |kind: &str, on: i32| [("toggle-type", variant(kind)), ("toggle-state", variant(on))];
        let [check, checked] = toggle("checkmark", 1);
        let [radio_a, on] = toggle("radio", 1);
        let [radio_b, off] = toggle("radio", 0);
        let submenu = || ("children-display", variant("submenu"));
        let later = if self.filled { vec![node(12, [label("Filled in")], vec![])] } else { vec![] };
        let entries = vec![
            node(1, [label(&self.first)], vec![]),
            node(2, [("type", variant("separator"))], vec![]),
            node(3, [label("_Checked"), check, checked], vec![]),
            node(4, [label("Radio _A"), radio_a, on], vec![]),
            node(5, [label("Radio _B"), radio_b, off], vec![]),
            node(6, [label("Not _now"), ("enabled", variant(false))], vec![]),
            node(7, [label("_Folder"), ("icon-name", variant("folder"))], vec![]),
            node(8, [("type", variant("separator"))], vec![]),
            node(9, [label("_More"), submenu()], vec![node(10, [label("Deep__er")], vec![])]),
            node(11, [label("_Later"), submenu()], later),
        ];
        (self.revision, node(0, [submenu()], entries))
    }

    fn event(&self, id: i32, event: &str, _data: Variant<'_>, _time: u32) {
        say(&format!("{event} {id}"));
    }

    async fn about_to_show(&mut self, id: i32) -> bool {
        if id != 11 || self.filled {
            return false;
        }
        self.filled = true;
        self.revision += 1;
        true
    }

    #[zbus(signal)]
    async fn layout_updated(emitter: &SignalEmitter<'_>, revision: u32, parent: i32) -> zbus::Result<()>;
}

async fn follow(bus: &Connection, command: &str) -> zbus::Result<()> {
    let item = bus.object_server().interface::<_, Item>(ITEM).await?;
    let menu = bus.object_server().interface::<_, Menu>(MENU).await?;
    let (verb, argument) = command.split_once(' ').unwrap_or((command, ""));
    {
        let mut i = item.get_mut().await;
        match verb {
            "icon" => (i.icon, i.icon_name) = (pixmaps(argument), String::new()),
            "name" => {
                let (name, path) = argument.split_once(' ').unwrap_or((argument, ""));
                (i.icon_name, i.icon_theme_path) = (name.into(), path.into());
            }
            "overlay" => i.overlay = pixmaps(argument),
            "attention" => i.attention = pixmaps(argument),
            "status" => i.status = argument.into(),
            "label" => {
                let mut m = menu.get_mut().await;
                (m.first, m.revision) = (argument.into(), m.revision + 1);
                return Menu::layout_updated(menu.signal_emitter(), m.revision, 0).await;
            }
            other => say(&format!("unknown command {other}")),
        }
    }
    match verb {
        "status" => Item::new_status(item.signal_emitter(), argument).await,
        _ => Item::new_icon(item.signal_emitter()).await,
    }
}

async fn start(id: String, color: &str) -> zbus::Result<Connection> {
    let item = Item { id, status: "Active".into(), icon: pixmaps(color), ..Item::default() };
    let menu = Menu { first: "_Open".into(), filled: false, revision: 1 };
    let bus = zbus::connection::Builder::session().serve_at(ITEM, item).serve_at(MENU, menu).build().await?;
    Ok(bus)
}

async fn keep_registered(bus: Connection) -> zbus::Result<()> {
    let name = bus.unique_name().expect("a bus connection has a name").to_string();
    let watcher = zbus::Proxy::new(&bus, WATCHER, "/StatusNotifierWatcher", WATCHER).await?;
    let mut owners = watcher.receive_owner_changed().await?;
    loop {
        if watcher.call_method("RegisterStatusNotifierItem", &name).await.is_ok() {
            say("registered");
        }
        while let Some(None) = std::future::poll_fn(|cx| Pin::new(&mut owners).poll_next(cx)).await {}
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(id), Some(color)) = (args.next(), args.next()) else {
        eprintln!("usage: tray_item ID COLOR");
        std::process::exit(2);
    };
    let bus = zbus::block_on(start(id, &color)).expect("a session bus");
    let registering = keep_registered(bus.clone());
    std::thread::spawn(move || zbus::block_on(registering));
    for line in std::io::stdin().lock().lines() {
        zbus::block_on(follow(&bus, line.expect("text").trim())).expect("the session bus");
    }
}
