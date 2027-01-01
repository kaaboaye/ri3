//! NetworkManager, BlueZ and logind, on one connection to the system bus and a thread of its own.
//!
//! As in the tray ([`crate::tray`]), calls are sent without waiting and their replies come in with the signals. None of the
//! services is started for the bar's sake. While the panel is closed it listens only to what the icons show: nothing about
//! the networks around, which change their strength all the time.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::pin::Pin;
use std::task::Poll;

use futures_channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use futures_channel::oneshot;
use futures_core::Stream;
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel, Sender};
use zbus::message::{Flags, Header, Type};
use zbus::{Connection, Message, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use super::bluetooth::{self, Agent, Answer, Bluetooth, Question, Work};
use super::network::{self, Attempt, Failure, Network, Profile, Security, Settings};
use super::objects::{Interfaces, Objects, props};

const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const LOGIN: &str = "org.freedesktop.login1";
const ROOT: &str = "/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// The panel is open (or not any more): everything is wanted.
    Watch(bool),
    Wifi(bool),
    /// Connects to a network, a new one with its password if it has one.
    Connect { ssid: String, password: Option<String> },
    Disconnect,
    BluetoothPower(bool),
    BluetoothConnect { device: String, on: bool },
    /// Looks for new devices, which may ask things while they are paired.
    Discover(bool),
    Pair(String),
    Answer(Answer),
    Session(Session),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    Lock,
    Suspend,
    Restart,
    PowerOff,
}

#[derive(Debug)]
pub enum Event {
    /// `None` while NetworkManager does not run.
    Network(Option<Network>),
    /// `None` without an adapter.
    Bluetooth(Option<Bluetooth>),
    /// Something the user asked for did not work, in words.
    Failed(String),
}

pub enum Input {
    Command(Command),
    /// From the Bluetooth agent.
    Ask(Question, oneshot::Sender<Answer>),
    Show(Question),
    Cancelled,
    Stop,
}

/// What a method call that is still to be answered was for.
enum Call {
    Owner(Service),
    Objects(Service),
    Profile(String),
    /// A connection of the user's, by the network's name.
    Activate,
    AddAndActivate,
    /// The settings of a saved network that gets a new password.
    Settings { profile: String, password: String },
    Updated { profile: String },
    Wifi,
    Power { on: bool, again: bool },
    Connect(String),
    Pair(String),
    Session(Session),
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Service {
    NetworkManager,
    Bluez,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Service::NetworkManager => network::NAME,
            Service::Bluez => bluetooth::NAME,
        }
    }

    /// Where its object manager is.
    fn root(self) -> &'static str {
        match self {
            Service::NetworkManager => "/org/freedesktop",
            Service::Bluez => ROOT,
        }
    }
}

/// The bar's end of the thread, which ends when this is dropped.
pub struct SystemBus {
    inputs: UnboundedSender<Input>,
}

impl SystemBus {
    pub fn start() -> std::io::Result<(SystemBus, Channel<Event>)> {
        let (sender, receiver) = mpsc::unbounded();
        let (events, channel) = channel::channel();
        let to_self = sender.clone();
        std::thread::Builder::new().name("system bus".into()).spawn(move || {
            if let Err(err) = zbus::block_on(run(events, to_self, receiver)) {
                eprintln!("ri3-bar: no network and Bluetooth controls: {err}");
            }
        })?;
        Ok((SystemBus { inputs: sender }, channel))
    }

    pub fn send(&self, command: Command) {
        let _ = self.inputs.unbounded_send(Input::Command(command));
    }
}

impl Drop for SystemBus {
    fn drop(&mut self) {
        let _ = self.inputs.unbounded_send(Input::Stop);
    }
}

struct Host {
    bus: Connection,
    events: Sender<Event>,
    calls: HashMap<NonZeroU32, Call>,
    /// The panel is open.
    watching: bool,
    /// Whether NetworkManager's objects are being fetched, and have changed again since.
    fetching: bool,
    stale: bool,
    network_runs: bool,
    networks: Objects,
    profiles: HashMap<String, Profile>,
    attempt: Option<Attempt>,
    shown_network: Option<Network>,
    bluez: Objects,
    work: Work,
    /// Registered with BlueZ.
    agent: bool,
    answer: Option<oneshot::Sender<Answer>>,
    shown_bluetooth: Option<Bluetooth>,
}

async fn run(events: Sender<Event>, to_self: UnboundedSender<Input>, mut inputs: UnboundedReceiver<Input>) -> zbus::Result<()> {
    let agent = Agent { inputs: to_self };
    let bus = zbus::connection::Builder::system().serve_at(bluetooth::AGENT_PATH, agent).build().await?;
    let mut messages = MessageStream::from(&bus);
    let mut host = Host {
        bus,
        events,
        calls: HashMap::new(),
        watching: false,
        fetching: false,
        stale: false,
        network_runs: false,
        networks: Objects::default(),
        profiles: HashMap::new(),
        attempt: None,
        shown_network: None,
        bluez: Objects::default(),
        work: Work::default(),
        agent: false,
        answer: None,
        shown_bluetooth: None,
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
            Ok(Some(Input::Ask(question, answer))) => {
                host.work.question = Some(question);
                host.answer = Some(answer);
            }
            Ok(Some(Input::Show(question))) => host.work.question = Some(question),
            Ok(Some(Input::Cancelled)) => host.forget_question(),
            Ok(Some(Input::Stop) | None) => return Ok(()),
            Err(Some(message)) => host.message(&message?).await?,
            Err(None) => return Err(zbus::Error::InputOutput(std::sync::Arc::new(std::io::ErrorKind::BrokenPipe.into()))),
        }
        host.tell();
    }
}

fn path_text(path: &OwnedObjectPath) -> String {
    path.as_str().to_string()
}

impl Host {
    async fn start(&mut self) -> zbus::Result<()> {
        for service in [Service::NetworkManager, Service::Bluez] {
            let name = service.name();
            self.match_rule("AddMatch", &format!("type='signal',sender='{DBUS}',member='NameOwnerChanged',arg0='{name}'")).await?;
            self.call((DBUS, DBUS_PATH, DBUS), "GetNameOwner", &name, Call::Owner(service)).await?;
        }
        // The network's state and the connections; the rest while the panel is open.
        let (name, path) = (network::NAME, network::PATH);
        for rule in [format!("path='{path}'"), format!("path_namespace='{path}/ActiveConnection'")] {
            let rule = format!("type='signal',sender='{name}',interface='{PROPERTIES}',{rule}");
            self.match_rule("AddMatch", &rule).await?;
        }
        self.match_rule("AddMatch", &format!("type='signal',sender='{}'", bluetooth::NAME)).await
    }

    // ----- messages -----

    async fn call<B>(&mut self, to: (&str, &str, &str), method: &str, body: &B, purpose: Call) -> zbus::Result<()>
    where
        B: serde::ser::Serialize + zbus::DynamicType,
    {
        let message = Message::method_call(to.1, method).destination(to.0).interface(to.2);
        let message = message.with_flags(Flags::NO_AUTO_START).build(body)?;
        self.calls.insert(message.primary_header().serial_num(), purpose);
        self.bus.send(&message).await
    }

    async fn match_rule(&mut self, method: &str, rule: &str) -> zbus::Result<()> {
        self.call((DBUS, DBUS_PATH, DBUS), method, &rule, Call::Ignore).await
    }

    async fn message(&mut self, message: &Message) -> zbus::Result<()> {
        let header = message.header();
        match message.message_type() {
            Type::Signal => self.signal(message, &header).await,
            Type::MethodReturn | Type::Error => {
                let Some(call) = header.reply_serial().and_then(|serial| self.calls.remove(&serial)) else { return Ok(()) };
                if message.message_type() == Type::MethodReturn {
                    return self.reply(call, message).await;
                }
                let name = header.error_name().map_or(String::new(), ToString::to_string);
                let text = message.body().deserialize::<String>().unwrap_or_default();
                self.failed(call, &name, &text).await
            }
            // The object server answers calls to the agent.
            Type::MethodCall => Ok(()),
        }
    }

    async fn signal(&mut self, message: &Message, header: &Header<'_>) -> zbus::Result<()> {
        let (Some(interface), Some(member)) = (header.interface(), header.member()) else { return Ok(()) };
        let path = header.path().map_or("", |p| p.as_str());
        let bluez = path == ROOT || path.starts_with(bluetooth::PATH);
        let body = message.body();
        match (interface.as_str(), member.as_str()) {
            (DBUS, "NameOwnerChanged") => {
                let Ok((name, _, owner)) = body.deserialize::<(&str, &str, &str)>() else { return Ok(()) };
                let service = if name == network::NAME { Service::NetworkManager } else { Service::Bluez };
                if owner.is_empty() { self.gone(service) } else { self.fetch(service).await? }
            }
            (PROPERTIES, "PropertiesChanged") => {
                let Ok((interface, changed, _)) = body.deserialize::<(String, HashMap<String, OwnedVariant>, Vec<String>)>() else {
                    return Ok(());
                };
                let objects = if bluez { &mut self.bluez } else { &mut self.networks };
                let known = objects.change(path, &interface, props(&changed));
                if bluez {
                    return Ok(());
                }
                if interface == network::ACTIVE && self.attempt.as_ref().is_some_and(|a| a.failed.is_some()) {
                    // A network it is connected to now has no old failures.
                    self.forget_success();
                }
                // While the panel is closed new objects are not announced.
                if !known || !self.watching {
                    self.fetch(Service::NetworkManager).await?;
                }
            }
            (OBJECT_MANAGER, "InterfacesAdded") => {
                let Ok((path, interfaces)) = body.deserialize::<(OwnedObjectPath, Interfaces)>() else { return Ok(()) };
                let path = path_text(&path);
                if bluez {
                    self.bluez.add(path, &interfaces);
                } else {
                    let profile = interfaces.contains_key(network::PROFILE);
                    self.networks.add(path.clone(), &interfaces);
                    if profile {
                        self.fetch_profile(path).await?;
                    }
                }
            }
            (OBJECT_MANAGER, "InterfacesRemoved") => {
                let Ok((path, interfaces)) = body.deserialize::<(OwnedObjectPath, Vec<String>)>() else { return Ok(()) };
                let objects = if bluez { &mut self.bluez } else { &mut self.networks };
                objects.remove(path.as_str(), &interfaces);
                self.profiles.remove(path.as_str());
            }
            (network::PROFILE, "Updated") => self.fetch_profile(path.to_string()).await?,
            (network::DEVICE, "StateChanged") => {
                let Ok((state, _, reason)) = body.deserialize::<(u32, u32, u32)>() else { return Ok(()) };
                let wifi = network::wifi_device(&self.networks) == Some(path);
                if wifi && i64::from(state) == network::FAILED {
                    self.attempt_failed(network::failure(reason.into())).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn reply(&mut self, call: Call, message: &Message) -> zbus::Result<()> {
        let body = message.body();
        match call {
            Call::Owner(service) => self.fetch(service).await?,
            Call::Objects(service) => {
                let Ok(all) = body.deserialize::<HashMap<OwnedObjectPath, Interfaces>>() else { return Ok(()) };
                let all = all.into_iter().map(|(path, interfaces)| (path_text(&path), interfaces));
                if service == Service::Bluez {
                    self.bluez.replace(all);
                    return Ok(());
                }
                self.networks.replace(all);
                self.network_runs = true;
                self.fetching = false;
                let profiles: Vec<String> = self.networks.with(network::PROFILE).map(|(path, _)| path.to_string()).collect();
                self.profiles.retain(|path, _| profiles.contains(path));
                for profile in profiles {
                    if !self.profiles.contains_key(&profile) {
                        self.fetch_profile(profile).await?;
                    }
                }
                if std::mem::take(&mut self.stale) {
                    self.fetch(Service::NetworkManager).await?;
                }
            }
            Call::Profile(path) => {
                let Ok(settings) = body.deserialize::<HashMap<String, HashMap<String, OwnedVariant>>>() else { return Ok(()) };
                let ssid = settings.get("802-11-wireless").map(props).map(|wireless| {
                    String::from_utf8_lossy(&super::objects::Face::of(&wireless).bytes("ssid")).into_owned()
                });
                self.profiles.insert(path, Profile { ssid: ssid.unwrap_or_default() });
            }
            Call::AddAndActivate => {
                if let (Ok((profile, _)), Some(attempt)) =
                    (body.deserialize::<(OwnedObjectPath, OwnedObjectPath)>(), &mut self.attempt)
                {
                    attempt.new_profile = Some(path_text(&profile));
                }
            }
            Call::Settings { profile, password } => {
                let Ok(settings) = body.deserialize::<HashMap<String, HashMap<String, OwnedVariant>>>() else { return Ok(()) };
                let mut settings: Settings = settings
                    .into_iter()
                    .map(|(name, section)| (name, section.into_iter().map(|(k, v)| (k, Variant::from(v))).collect()))
                    .collect();
                let ssid = self.profiles.get(&profile).map(|p| p.ssid.clone()).unwrap_or_default();
                let wpa3_only = matches!(self.access_point(&ssid), Some((_, _, Security::Password { wpa3_only: true })));
                network::change_password(&mut settings, wpa3_only, &password);
                let to = (network::NAME, profile.as_str(), network::PROFILE);
                self.call(to, "Update", &settings, Call::Updated { profile: profile.clone() }).await?;
            }
            Call::Updated { profile } => self.activate(&profile).await?,
            Call::Power { on, .. } if on => self.work.failed.clear(),
            Call::Connect(device) => self.work.busy.retain(|d| *d != device),
            Call::Pair(device) => {
                self.forget_question();
                let trusted = (bluetooth::DEVICE, "Trusted", Variant::from(true));
                self.call((bluetooth::NAME, &device, PROPERTIES), "Set", &trusted, Call::Ignore).await?;
                self.call((bluetooth::NAME, &device, bluetooth::DEVICE), "Connect", &(), Call::Connect(device.clone())).await?;
            }
            Call::Activate | Call::Wifi | Call::Power { .. } | Call::Session(_) | Call::Ignore => {}
        }
        Ok(())
    }

    /// A call was answered with an error.
    async fn failed(&mut self, call: Call, name: &str, message: &str) -> zbus::Result<()> {
        let report = |what: &str| {
            let why = if message.is_empty() { name } else { message };
            let _ = self.events.send(Event::Failed(format!("{what}: {why}")));
        };
        match call {
            Call::Objects(Service::NetworkManager) => self.fetching = false,
            Call::Activate | Call::AddAndActivate | Call::Updated { .. } | Call::Settings { .. } => {
                eprintln!("ri3-bar: NetworkManager: {message}");
                self.attempt_failed(Failure::Other).await?;
            }
            Call::Wifi => report("Wi-Fi"),
            Call::Power { on: true, again: true } if unblock_bluetooth() => self.power(true, false).await?,
            Call::Power { .. } => report("Bluetooth"),
            Call::Connect(device) | Call::Pair(device) => {
                self.work.busy.retain(|d| *d != device);
                self.work.failed.retain(|(d, _)| *d != device);
                self.work.failed.push((device, bluetooth::why(name, message)));
                self.forget_question();
            }
            Call::Session(what) => report(match what {
                Session::Lock => "Lock",
                Session::Suspend => "Suspend",
                Session::Restart => "Restart",
                Session::PowerOff => "Power off",
            }),
            Call::Owner(_) | Call::Objects(Service::Bluez) | Call::Profile(_) | Call::Ignore => {}
        }
        Ok(())
    }

    // ----- what the services have -----

    fn gone(&mut self, service: Service) {
        match service {
            Service::NetworkManager => {
                self.network_runs = false;
                (self.fetching, self.stale) = (false, false);
                self.networks = Objects::default();
                self.profiles.clear();
                self.attempt = None;
            }
            Service::Bluez => {
                self.bluez = Objects::default();
                self.work = Work::default();
                self.agent = false;
            }
        }
    }

    async fn fetch(&mut self, service: Service) -> zbus::Result<()> {
        if service == Service::NetworkManager && std::mem::replace(&mut self.fetching, true) {
            self.stale = true;
            return Ok(());
        }
        self.call((service.name(), service.root(), OBJECT_MANAGER), "GetManagedObjects", &(), Call::Objects(service)).await
    }

    async fn fetch_profile(&mut self, path: String) -> zbus::Result<()> {
        self.call((network::NAME, &path, network::PROFILE), "GetSettings", &(), Call::Profile(path.clone())).await
    }

    /// Tells the bar what changed.
    fn tell(&mut self) {
        let network = self.network_runs.then(|| network::show(&self.networks, &self.profiles, self.attempt.as_ref()));
        if network != self.shown_network {
            self.shown_network.clone_from(&network);
            let _ = self.events.send(Event::Network(network));
        }
        let bluetooth = bluetooth::show(&self.bluez, &self.work);
        if bluetooth != self.shown_bluetooth {
            self.shown_bluetooth.clone_from(&bluetooth);
            let _ = self.events.send(Event::Bluetooth(bluetooth));
        }
    }

    // ----- what the bar asks for -----

    async fn command(&mut self, command: Command) -> zbus::Result<()> {
        match command {
            Command::Watch(on) => self.watch(on).await,
            Command::Wifi(on) => {
                let body = (network::NAME, "WirelessEnabled", Variant::from(on));
                self.call((network::NAME, network::PATH, PROPERTIES), "Set", &body, Call::Wifi).await
            }
            Command::Connect { ssid, password } => self.connect(ssid, password).await,
            Command::Disconnect => {
                let Some(device) = network::wifi_device(&self.networks).map(ToString::to_string) else { return Ok(()) };
                self.call((network::NAME, &device, network::DEVICE), "Disconnect", &(), Call::Ignore).await
            }
            Command::BluetoothPower(on) => self.power(on, true).await,
            Command::BluetoothConnect { device, on } => {
                self.start_work(&device);
                let method = if on { "Connect" } else { "Disconnect" };
                self.call((bluetooth::NAME, &device, bluetooth::DEVICE), method, &(), Call::Connect(device.clone())).await
            }
            Command::Discover(on) => self.discover(on).await,
            Command::Pair(device) => {
                self.start_work(&device);
                self.call((bluetooth::NAME, &device, bluetooth::DEVICE), "Pair", &(), Call::Pair(device.clone())).await
            }
            Command::Answer(answer) => {
                if let Some(waiting) = self.answer.take() {
                    let _ = waiting.send(answer);
                }
                self.work.question = None;
                Ok(())
            }
            Command::Session(what) => {
                let call = Call::Session(what);
                let manager = (LOGIN, "/org/freedesktop/login1", "org.freedesktop.login1.Manager");
                // `true`: polkit may ask, for example while others are logged in.
                match what {
                    Session::Lock => {
                        let session = (LOGIN, "/org/freedesktop/login1/session/auto", "org.freedesktop.login1.Session");
                        self.call(session, "Lock", &(), call).await
                    }
                    Session::Suspend => self.call(manager, "Suspend", &true, call).await,
                    Session::Restart => self.call(manager, "Reboot", &true, call).await,
                    Session::PowerOff => self.call(manager, "PowerOff", &true, call).await,
                }
            }
        }
    }

    async fn watch(&mut self, on: bool) -> zbus::Result<()> {
        if std::mem::replace(&mut self.watching, on) == on {
            return Ok(());
        }
        let method = if on { "AddMatch" } else { "RemoveMatch" };
        let (name, path) = (network::NAME, network::PATH);
        for rule in [format!("path_namespace='{path}'"), "path='/org/freedesktop'".to_string()] {
            self.match_rule(method, &format!("type='signal',sender='{name}',{rule}")).await?;
        }
        if !on {
            self.work.failed.clear();
            self.attempt.take_if(|a| a.failed.is_some());
            return self.discover(false).await;
        }
        if self.network_runs {
            self.fetch(Service::NetworkManager).await?;
            if let Some(device) = network::wifi_device(&self.networks).map(ToString::to_string) {
                let options = HashMap::<&str, Variant<'_>>::new();
                self.call((name, &device, network::WIRELESS), "RequestScan", &options, Call::Ignore).await?;
            }
        }
        Ok(())
    }

    /// The Wi-Fi card and the best access point of a network.
    fn access_point(&self, ssid: &str) -> Option<(String, String, Security)> {
        let device = network::wifi_device(&self.networks)?;
        let (point, security) = network::best_access_point(&self.networks, device, ssid)?;
        Some((device.to_string(), point.to_string(), security))
    }

    async fn connect(&mut self, ssid: String, password: Option<String>) -> zbus::Result<()> {
        let Some((device, point, security)) = self.access_point(&ssid) else { return Ok(()) };
        let profile = self.profiles.iter().find(|(_, p)| p.ssid == ssid).map(|(path, _)| path.clone());
        self.attempt = Some(Attempt { ssid, new_profile: None, failed: None });
        match (profile, password) {
            (Some(profile), Some(password)) => {
                let to = (network::NAME, profile.as_str(), network::PROFILE);
                self.call(to, "GetSettings", &(), Call::Settings { profile: profile.clone(), password }).await
            }
            (Some(profile), None) => self.activate(&profile).await,
            (None, password) => {
                let settings = network::new_settings(security, password.as_deref());
                let (Ok(device), Ok(point)) = (ObjectPath::try_from(device), ObjectPath::try_from(point)) else { return Ok(()) };
                let to = (network::NAME, network::PATH, network::NAME);
                self.call(to, "AddAndActivateConnection", &(settings, device, point), Call::AddAndActivate).await
            }
        }
    }

    async fn activate(&mut self, profile: &str) -> zbus::Result<()> {
        let ssid = self.profiles.get(profile).map(|p| p.ssid.clone()).unwrap_or_default();
        let Some((device, point, _)) = self.access_point(&ssid) else { return Ok(()) };
        let paths = (ObjectPath::try_from(profile), ObjectPath::try_from(device), ObjectPath::try_from(point));
        let (Ok(profile), Ok(device), Ok(point)) = paths else { return Ok(()) };
        let to = (network::NAME, network::PATH, network::NAME);
        self.call(to, "ActivateConnection", &(profile, device, point), Call::Activate).await
    }

    async fn attempt_failed(&mut self, why: Failure) -> zbus::Result<()> {
        let Some(attempt) = self.attempt.as_mut().filter(|a| a.failed.is_none()) else { return Ok(()) };
        attempt.failed = Some(why);
        // A new network whose password was wrong is not one to keep.
        match attempt.new_profile.take().filter(|_| why == Failure::Password) {
            Some(profile) => self.call((network::NAME, &profile, network::PROFILE), "Delete", &(), Call::Ignore).await,
            None => Ok(()),
        }
    }

    fn forget_success(&mut self) {
        let wifi = network::show(&self.networks, &self.profiles, None).wifi;
        let connected = wifi.and_then(|w| w.networks.into_iter().find(|n| n.link == network::Link::Connected));
        if connected.is_some_and(|c| self.attempt.as_ref().is_some_and(|a| a.ssid == c.ssid)) {
            self.attempt = None;
        }
    }

    async fn power(&mut self, on: bool, again: bool) -> zbus::Result<()> {
        let Some(adapter) = bluetooth::adapter(&self.bluez).map(ToString::to_string) else { return Ok(()) };
        let body = (bluetooth::ADAPTER, "Powered", Variant::from(on));
        self.call((bluetooth::NAME, &adapter, PROPERTIES), "Set", &body, Call::Power { on, again }).await
    }

    fn start_work(&mut self, device: &str) {
        self.work.failed.retain(|(d, _)| d != device);
        if !self.work.busy.iter().any(|d| d == device) {
            self.work.busy.push(device.to_string());
        }
    }

    fn forget_question(&mut self) {
        self.work.question = None;
        self.answer = None;
    }

    /// Looks for devices, and answers for the user while new ones are paired.
    async fn discover(&mut self, on: bool) -> zbus::Result<()> {
        let Some(adapter) = bluetooth::adapter(&self.bluez).map(ToString::to_string) else { return Ok(()) };
        if std::mem::replace(&mut self.agent, on) == on {
            return Ok(());
        }
        let manager = (bluetooth::NAME, bluetooth::PATH, "org.bluez.AgentManager1");
        let Ok(agent) = ObjectPath::try_from(bluetooth::AGENT_PATH) else { return Ok(()) };
        if on {
            self.call(manager, "RegisterAgent", &(&agent, "KeyboardDisplay"), Call::Ignore).await?;
            self.call(manager, "RequestDefaultAgent", &agent, Call::Ignore).await?;
        } else {
            self.forget_question();
            self.call(manager, "UnregisterAgent", &agent, Call::Ignore).await?;
        }
        let method = if on { "StartDiscovery" } else { "StopDiscovery" };
        self.call((bluetooth::NAME, &adapter, bluetooth::ADAPTER), method, &(), Call::Ignore).await
    }
}

/// Bluetooth may be blocked (`rfkill`, airplane mode); who sits at the computer may unblock it. Returns whether it did.
fn unblock_bluetooth() -> bool {
    // `struct rfkill_event`: index, type (Bluetooth), operation (change all of a type), soft and hard block.
    let event = [0, 0, 0, 0, 2, 3, 0, 0];
    let device = std::fs::OpenOptions::new().write(true).open("/dev/rfkill");
    device.and_then(|mut device| std::io::Write::write_all(&mut device, &event)).is_ok()
}
