//! The tray's D-Bus side: finds the items through the watcher, keeps what they show up to date, passes clicks on
//! and fetches menus. It runs on a thread of its own, which also loads the icons.
//!
//! Everything is a message on one connection: calls are sent without waiting, and their replies come in with the
//! signals, so an application that does not answer holds nothing up.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::pin::Pin;
use std::task::Poll;

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures_core::Stream;
use ri3_icons::{Icons, Image};
use smithay_client_toolkit::reexports::calloop::channel::Sender;
use zbus::fdo::RequestNameFlags;
use zbus::message::{Flags, Header, Type};
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedVariant, Variant};

use super::dbusmenu::{Entry, IconSource};
use super::item::{Look, Properties, Status, Vardict, named_icon};
use super::watcher::{self, Watcher};
use super::{Event, ItemId};

const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Activate,
    SecondaryActivate,
}

/// What the bar asks for.
#[derive(Debug)]
pub enum Command {
    /// Icons are drawn differently now.
    Look(Look),
    /// A click at `at` in global coordinates.
    Click { item: ItemId, click: Click, at: (i32, i32) },
    /// `delta` wheel clicks, down and right positive.
    Scroll { item: ItemId, delta: i32, vertical: bool },
    /// Fetches the item's menu (or lets an item without one show its own).
    OpenMenu { item: ItemId, at: (i32, i32) },
    /// A submenu appeared or disappeared.
    Submenu { id: i32, shown: bool },
    /// An entry was chosen.
    Choose(i32),
    CloseMenu,
}

pub enum Input {
    Command(Command),
    /// From the watcher: report when this bus name goes away.
    Watch(String),
    Stop,
}

/// What a method call that is still to be answered was for.
enum Call {
    /// Who owns the watcher's name.
    WatcherOwner,
    RegisteredItems,
    /// Whether the bus name of an item registered with our watcher (still) exists.
    Exists(String),
    Properties(ItemId),
    Activate { item: ItemId, at: (i32, i32) },
    AboutToShow { menu: u32 },
    Layout { menu: u32 },
}

struct Item {
    id: ItemId,
    service: String,
    path: String,
    /// The unique name behind `service`, which its signals come from. Known once it answered.
    owner: Option<String>,
    /// Its properties are being fetched, and have changed again since.
    fetching: bool,
    stale: bool,
    menu: Option<String>,
    shown: bool,
}

struct Menu {
    /// Distinguishes it from menus opened earlier, whose replies may still come in.
    number: u32,
    item: ItemId,
    service: String,
    path: String,
    rule: Option<MatchRule<'static>>,
    /// The bar has got it.
    open: bool,
    fetching: bool,
    stale: bool,
}

pub struct Host {
    bus: Connection,
    events: Sender<Event>,
    /// Loaded with the first item.
    icons: Option<Icons>,
    look: Look,
    watcher: Option<String>,
    items: Vec<Item>,
    menu: Option<Menu>,
    calls: HashMap<NonZeroU32, Call>,
    /// For numbering items and menus.
    counter: u32,
}

/// Runs the tray until the bar stops it or the bus goes away.
pub async fn run(
    look: Look,
    events: Sender<Event>,
    to_self: UnboundedSender<Input>,
    mut inputs: UnboundedReceiver<Input>,
) -> zbus::Result<()> {
    let bus =
        zbus::connection::Builder::session().serve_at(watcher::PATH, Watcher::new(to_self)).build().await?;
    let mut messages = MessageStream::from(&bus);
    let mut host = Host {
        bus,
        events,
        icons: None,
        look,
        watcher: None,
        items: Vec::new(),
        menu: None,
        calls: HashMap::new(),
        counter: 0,
    };
    host.start().await?;
    loop {
        let next = std::future::poll_fn(|cx| {
            if let Poll::Ready(input) = Pin::new(&mut inputs).poll_next(cx) {
                return Poll::Ready(Ok(input));
            }
            Pin::new(&mut messages).poll_next(cx).map(Err)
        });
        match next.await {
            Ok(Some(Input::Command(command))) => host.command(command).await?,
            Ok(Some(Input::Watch(service))) => host.watch(service).await?,
            Ok(Some(Input::Stop) | None) => return Ok(()),
            Err(Some(message)) => host.message(&message?).await?,
            Err(None) => return Err(zbus::Error::InputOutput(std::sync::Arc::new(std::io::ErrorKind::BrokenPipe.into()))),
        }
    }
}

impl Host {
    async fn start(&mut self) -> zbus::Result<()> {
        self.add_match(&owner_changed(watcher::NAME)?).await?;
        let signals = MatchRule::builder().msg_type(Type::Signal).sender(watcher::NAME).interface(watcher::NAME);
        self.add_match(&signals.path(watcher::PATH).build()?).await?;
        // Hosts are told apart by this name.
        let name = format!("org.kde.StatusNotifierHost-{}", std::process::id());
        let _ = self.bus.request_name(name).await;
        // Without `DO_NOT_QUEUE` the bus hands the name over when the program that has it now exits.
        self.bus.request_name_with_flags(watcher::NAME, RequestNameFlags::empty()).await?;
        self.call((DBUS, DBUS_PATH, DBUS), "GetNameOwner", &watcher::NAME, Call::WatcherOwner).await
    }

    // ----- messages -----

    /// Calls `method` of the interface at (bus name, path, interface) and remembers what for.
    async fn call<B>(&mut self, to: (&str, &str, &str), method: &str, body: &B, purpose: Call) -> zbus::Result<()>
    where
        B: serde::ser::Serialize + zbus::DynamicType,
    {
        let message = Message::method_call(to.1, method).destination(to.0).interface(to.2).build(body)?;
        self.calls.insert(message.primary_header().serial_num(), purpose);
        self.bus.send(&message).await
    }

    /// Calls a method nobody waits for.
    async fn tell<B>(&self, to: (&str, &str, &str), method: &str, body: &B) -> zbus::Result<()>
    where
        B: serde::ser::Serialize + zbus::DynamicType,
    {
        let call = Message::method_call(to.1, method).destination(to.0).interface(to.2);
        self.bus.send(&call.with_flags(Flags::NO_REPLY_EXPECTED).build(body)?).await
    }

    async fn add_match(&self, rule: &MatchRule<'_>) -> zbus::Result<()> {
        self.tell((DBUS, DBUS_PATH, DBUS), "AddMatch", &rule.to_string()).await
    }

    async fn remove_match(&self, rule: &MatchRule<'_>) -> zbus::Result<()> {
        self.tell((DBUS, DBUS_PATH, DBUS), "RemoveMatch", &rule.to_string()).await
    }

    async fn message(&mut self, message: &Message) -> zbus::Result<()> {
        let header = message.header();
        match message.message_type() {
            Type::Signal => self.signal(message, &header).await,
            Type::MethodReturn | Type::Error => {
                let Some(call) = header.reply_serial().and_then(|serial| self.calls.remove(&serial)) else { return Ok(()) };
                if message.message_type() == Type::Error { self.failed(call).await } else { self.reply(call, message, &header).await }
            }
            // The object server answers calls to the watcher.
            Type::MethodCall => Ok(()),
        }
    }

    async fn signal(&mut self, message: &Message, header: &Header<'_>) -> zbus::Result<()> {
        let (Some(interface), Some(member), Some(sender)) = (header.interface(), header.member(), header.sender()) else {
            return Ok(());
        };
        let path = header.path().map_or("", |p| p.as_str());
        match (interface.as_str(), member.as_str()) {
            (DBUS, "NameOwnerChanged") => {
                let body = message.body();
                let Ok((name, _, new)) = body.deserialize::<(&str, &str, &str)>() else { return Ok(()) };
                if name == watcher::NAME {
                    return self.follow_watcher(new.to_string()).await;
                }
                if new.is_empty() { self.name_gone(name).await } else { Ok(()) }
            }
            (watcher::NAME, "StatusNotifierItemRegistered") => match message.body().deserialize::<&str>() {
                Ok(item) => self.add_item(item).await,
                Err(_) => Ok(()),
            },
            (watcher::NAME, "StatusNotifierItemUnregistered") => {
                if let Ok(item) = message.body().deserialize::<&str>() {
                    self.remove_items(|i| i.is(item)).await?;
                }
                Ok(())
            }
            // Titles and tooltips are not shown.
            (ITEM, "NewTitle" | "NewToolTip" | "XAyatanaNewLabel") => Ok(()),
            (ITEM, _) => {
                let from = |i: &&Item| i.path == path && i.owner.as_deref() == Some(sender.as_str());
                let Some(id) = self.items.iter().find(from).map(|i| i.id) else { return Ok(()) };
                self.fetch_properties(id).await
            }
            (MENU, "LayoutUpdated" | "ItemsPropertiesUpdated") => {
                if self.menu.as_ref().is_some_and(|m| m.path == path) { self.fetch_layout().await } else { Ok(()) }
            }
            _ => Ok(()),
        }
    }

    async fn reply(&mut self, call: Call, message: &Message, header: &Header<'_>) -> zbus::Result<()> {
        let body = message.body();
        match call {
            Call::WatcherOwner => match body.deserialize::<String>() {
                Ok(owner) => self.follow_watcher(owner).await,
                Err(_) => Ok(()),
            },
            Call::RegisteredItems => {
                let items = body.deserialize::<OwnedVariant>().ok().and_then(|v| Vec::<String>::try_from(v).ok());
                let items = items.unwrap_or_default();
                self.remove_items(|i| !items.iter().any(|item| i.is(item))).await?;
                for item in items {
                    self.add_item(&item).await?;
                }
                Ok(())
            }
            Call::Properties(id) => {
                let Some(item) = self.items.iter_mut().find(|i| i.id == id) else { return Ok(()) };
                item.fetching = false;
                item.owner = header.sender().map(ToString::to_string);
                if std::mem::take(&mut item.stale) {
                    return self.fetch_properties(id).await;
                }
                if let Ok(properties) = body.deserialize::<Vardict>() {
                    self.show_item(id, &Properties::parse(properties));
                }
                Ok(())
            }
            Call::AboutToShow { menu } => {
                let changed = body.deserialize::<bool>().unwrap_or(false);
                if changed && self.menu.as_ref().is_some_and(|m| m.number == menu) { self.fetch_layout().await } else { Ok(()) }
            }
            Call::Layout { menu } => self.layout(menu, message).await,
            Call::Exists(_) | Call::Activate { .. } => Ok(()),
        }
    }

    /// A call was answered with an error.
    async fn failed(&mut self, call: Call) -> zbus::Result<()> {
        match call {
            Call::Exists(service) => self.name_gone(&service).await,
            Call::Properties(id) => {
                if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
                    eprintln!("ri3-bar: the tray item {}{} does not answer", item.service, item.path);
                    item.fetching = false;
                }
                Ok(())
            }
            // libappindicator's items have nothing but a menu.
            Call::Activate { item, at } => match self.items.iter().find(|i| i.id == item) {
                Some(i) if i.menu.is_some() => self.open_menu(item, at).await,
                _ => Ok(()),
            },
            Call::Layout { menu } if self.menu.as_ref().is_some_and(|m| m.number == menu) => self.close_menu().await,
            _ => Ok(()),
        }
    }

    // ----- the watcher and the items -----

    /// The watcher's name has a new owner (possibly this bar).
    async fn follow_watcher(&mut self, owner: String) -> zbus::Result<()> {
        if owner.is_empty() || self.watcher.as_ref() == Some(&owner) {
            return Ok(());
        }
        let ours = self.bus.unique_name().is_some_and(|n| n.as_str() == owner);
        self.watcher = Some(owner);
        if ours {
            // Taking over from another bar: not every application registers again.
            let watcher = self.bus.object_server().interface::<_, Watcher>(watcher::PATH).await?;
            for item in &self.items {
                watcher.get_mut().await.add(format!("{}{}", item.service, item.path), watcher.signal_emitter()).await;
            }
        }
        let host = format!("org.kde.StatusNotifierHost-{}", std::process::id());
        let to = (watcher::NAME, watcher::PATH, watcher::NAME);
        self.tell(to, "RegisterStatusNotifierHost", &host).await?;
        let property = (watcher::NAME, "RegisteredStatusNotifierItems");
        self.call((watcher::NAME, watcher::PATH, PROPERTIES), "Get", &property, Call::RegisteredItems).await
    }

    /// Our watcher got an item: watch its bus name.
    async fn watch(&mut self, service: String) -> zbus::Result<()> {
        match owner_changed(&service) {
            Ok(rule) => self.add_match(&rule).await?,
            // Not a bus name.
            Err(_) => return self.name_gone(&service).await,
        }
        // It may be gone already.
        self.call((DBUS, DBUS_PATH, DBUS), "GetNameOwner", &service.clone(), Call::Exists(service)).await
    }

    /// A bus name of an item in our watcher is gone.
    async fn name_gone(&mut self, service: &str) -> zbus::Result<()> {
        if let Ok(rule) = owner_changed(service) {
            self.remove_match(&rule).await?;
        }
        let watcher = self.bus.object_server().interface::<_, Watcher>(watcher::PATH).await?;
        watcher.get_mut().await.remove(service, watcher.signal_emitter()).await;
        Ok(())
    }

    async fn add_item(&mut self, name: &str) -> zbus::Result<()> {
        if let Some(item) = self.items.iter().find(|i| i.is(name)) {
            return self.fetch_properties(item.id).await;
        }
        let (service, path) = watcher::split_item(name);
        let item = Item {
            id: self.number(),
            service: service.to_string(),
            path: path.to_string(),
            owner: None,
            fetching: false,
            stale: false,
            menu: None,
            shown: false,
        };
        let Ok(rule) = item.signals() else {
            eprintln!("ri3-bar: ignoring the tray item {name:?}");
            return Ok(());
        };
        self.add_match(&rule).await?;
        let id = item.id;
        self.items.push(item);
        self.fetch_properties(id).await
    }

    async fn remove_items(&mut self, gone: impl Fn(&Item) -> bool) -> zbus::Result<()> {
        let (removed, kept) = std::mem::take(&mut self.items).into_iter().partition::<Vec<_>, _>(gone);
        self.items = kept;
        for item in removed {
            if let Ok(rule) = item.signals() {
                self.remove_match(&rule).await?;
            }
            if self.menu.as_ref().is_some_and(|m| m.item == item.id) {
                self.close_menu().await?;
            }
            if item.shown {
                let _ = self.events.send(Event::Gone(item.id));
            }
        }
        Ok(())
    }

    async fn fetch_properties(&mut self, id: ItemId) -> zbus::Result<()> {
        let Some(item) = self.items.iter_mut().find(|i| i.id == id) else { return Ok(()) };
        if std::mem::replace(&mut item.fetching, true) {
            item.stale = true;
            return Ok(());
        }
        let (service, path) = (item.service.clone(), item.path.clone());
        self.call((&service, &path, PROPERTIES), "GetAll", &ITEM, Call::Properties(id)).await
    }

    fn show_item(&mut self, id: ItemId, properties: &Properties) {
        let Some(item) = self.items.iter_mut().find(|i| i.id == id) else { return };
        item.menu.clone_from(&properties.menu);
        let event = if properties.status == Status::Passive {
            if !item.shown {
                return;
            }
            Event::Gone(id)
        } else {
            let icons = self.icons.get_or_insert_with(load_icons);
            Event::Item {
                id,
                name: properties.id.clone(),
                icon: properties.image(icons, self.look),
                opens_menu: properties.item_is_menu && properties.menu.is_some(),
            }
        };
        item.shown = properties.status != Status::Passive;
        let _ = self.events.send(event);
    }

    // ----- clicks and menus -----

    async fn command(&mut self, command: Command) -> zbus::Result<()> {
        let item_at = |id: ItemId| self.items.iter().find(|i| i.id == id).map(|i| (i.service.clone(), i.path.clone()));
        match command {
            Command::Look(look) => {
                self.look = look;
                for id in self.items.iter().map(|i| i.id).collect::<Vec<_>>() {
                    self.fetch_properties(id).await?;
                }
                Ok(())
            }
            Command::Click { item, click, at } => {
                let Some((service, path)) = item_at(item) else { return Ok(()) };
                let to = (service.as_str(), path.as_str(), ITEM);
                match click {
                    Click::Activate => self.call(to, "Activate", &at, Call::Activate { item, at }).await,
                    Click::SecondaryActivate => self.tell(to, "SecondaryActivate", &at).await,
                }
            }
            Command::Scroll { item, delta, vertical } => {
                let Some((service, path)) = item_at(item) else { return Ok(()) };
                let body = (delta, if vertical { "vertical" } else { "horizontal" });
                self.tell((&service, &path, ITEM), "Scroll", &body).await
            }
            Command::OpenMenu { item, at } => self.open_menu(item, at).await,
            Command::Submenu { id, shown } => {
                self.menu_event(id, if shown { "opened" } else { "closed" }).await?;
                let Some(menu) = self.menu.as_ref().filter(|_| shown) else { return Ok(()) };
                let (number, service, path) = (menu.number, menu.service.clone(), menu.path.clone());
                self.call((&service, &path, MENU), "AboutToShow", &id, Call::AboutToShow { menu: number }).await
            }
            Command::Choose(id) => self.menu_event(id, "clicked").await,
            Command::CloseMenu => self.close_menu().await,
        }
    }

    async fn open_menu(&mut self, id: ItemId, at: (i32, i32)) -> zbus::Result<()> {
        self.close_menu().await?;
        let Some(item) = self.items.iter().find(|i| i.id == id) else { return Ok(()) };
        let service = item.service.clone();
        let Some(path) = item.menu.clone() else {
            let path = item.path.clone();
            return self.tell((&service, &path, ITEM), "ContextMenu", &at).await;
        };
        let rule = MatchRule::builder().msg_type(Type::Signal).interface(MENU);
        let rule = rule.sender(service.as_str()).path(path.as_str()).build().ok().map(|r| r.to_owned());
        if let Some(rule) = &rule {
            self.add_match(rule).await?;
        }
        let number = self.number();
        self.menu = Some(Menu { number, item: id, service, path, rule, open: false, fetching: false, stale: false });
        self.menu_event(0, "opened").await?;
        let Some((service, path)) = self.menu.as_ref().map(|m| (m.service.clone(), m.path.clone())) else { return Ok(()) };
        // The application updates its menu before it answers the second call, so there is no need to wait.
        self.tell((&service, &path, MENU), "AboutToShow", &0i32).await?;
        self.fetch_layout().await
    }

    async fn close_menu(&mut self) -> zbus::Result<()> {
        self.menu_event(0, "closed").await?;
        let Some(menu) = self.menu.take() else { return Ok(()) };
        if let Some(rule) = &menu.rule {
            self.remove_match(rule).await?;
        }
        let _ = self.events.send(Event::MenuClosed(menu.item));
        Ok(())
    }

    async fn menu_event(&self, id: i32, event: &str) -> zbus::Result<()> {
        let Some(menu) = &self.menu else { return Ok(()) };
        self.tell((&menu.service, &menu.path, MENU), "Event", &(id, event, Variant::from(0i32), 0u32)).await
    }

    async fn fetch_layout(&mut self) -> zbus::Result<()> {
        let Some(menu) = &mut self.menu else { return Ok(()) };
        if std::mem::replace(&mut menu.fetching, true) {
            menu.stale = true;
            return Ok(());
        }
        let (number, service, path) = (menu.number, menu.service.clone(), menu.path.clone());
        // All levels, all properties.
        let body = (0i32, -1i32, Vec::<&str>::new());
        self.call((&service, &path, MENU), "GetLayout", &body, Call::Layout { menu: number }).await
    }

    async fn layout(&mut self, number: u32, message: &Message) -> zbus::Result<()> {
        let Some(menu) = self.menu.as_mut().filter(|m| m.number == number) else { return Ok(()) };
        menu.fetching = false;
        if std::mem::take(&mut menu.stale) {
            return self.fetch_layout().await;
        }
        type Node = (i32, Vardict, Vec<OwnedVariant>);
        let Ok((_revision, (id, properties, children))) = message.body().deserialize::<(u32, Node)>() else {
            return self.close_menu().await;
        };
        let icons = self.icons.get_or_insert_with(load_icons);
        let look = Look { size: self.look.menu_size, ..self.look };
        let mut icon = |source| match source {
            IconSource::Name(name) => named_icon(icons, &name, look, None),
            IconSource::Png(data) => Image::from_png(&data, look.size),
        };
        let root = Entry::parse(id, properties, children, &mut icon);
        let opening = !std::mem::replace(&mut menu.open, true);
        let _ = self.events.send(Event::Menu { item: menu.item, root, opening });
        Ok(())
    }

    fn number(&mut self) -> u32 {
        self.counter += 1;
        self.counter
    }
}

impl Item {
    /// Whether it is the item the watcher calls `name`.
    fn is(&self, name: &str) -> bool {
        watcher::split_item(name) == (&self.service, &self.path)
    }

    /// The match rule for its signals.
    fn signals(&self) -> zbus::Result<MatchRule<'_>> {
        let rule = MatchRule::builder().msg_type(Type::Signal).interface(ITEM);
        rule.sender(self.service.as_str()).path(self.path.as_str()).build()
    }
}

/// The icons of the user's GTK theme, or of GTK's own.
fn load_icons() -> Icons {
    Icons::new(Some(ri3_icons::gtk_icon_theme().as_deref().unwrap_or("Adwaita")))
}

/// The match rule for changes of the owner of a bus name.
fn owner_changed(name: &str) -> zbus::Result<MatchRule<'_>> {
    // Only to check the name: it becomes part of the rule's text.
    zbus::names::BusName::try_from(name)?;
    let rule = MatchRule::builder().msg_type(Type::Signal).sender(DBUS).interface(DBUS).path(DBUS_PATH);
    rule.member("NameOwnerChanged").add_arg(name).build()
}
