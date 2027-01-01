//! The PipeWire side of the sound controls, on a thread of its own: keeps a [`Graph`] of what PipeWire has and does what the
//! bar asks for. It only wakes up when something changes. What belongs together comes in one go: after a change it asks
//! PipeWire for a sign that everything before it has arrived, and only then tells the bar.
//!
//! Volumes go to the route of a sound card where a node has one, as `pactl` and `wpctl` do it, so that WirePlumber
//! remembers them for that port. Which device is the default, where an app plays, and WirePlumber's settings are metadata.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::device::{Device, DeviceChangeMask, DeviceListener};
use pw::metadata::{Metadata, MetadataListener};
use pw::node::{Node as NodeProxy, NodeChangeMask, NodeListener, NodeState};
use pw::spa::param::ParamType;
use pw::spa::pod::deserialize::PodDeserializer;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Property, Value, ValueArray};
use pw::spa::sys as spa_sys;
use pw::spa::utils::Id as SpaId;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel};

use super::audio::{Audio, Graph, Id, Props, Route, UnplugWatch, channel_volumes};

/// WirePlumber's settings for muting when a device goes away: wired and Bluetooth ones.
const MUTE_SETTINGS: [&str; 2] =
    ["device.routes.mute-on-alsa-playback-removed", "device.routes.mute-on-bluetooth-playback-removed"];
/// How long to wait for a PipeWire that went away or was never there, more and more up to this.
const RETRY_MAX: Duration = Duration::from_secs(64);

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// The volume of a device or an app, as the user sees it.
    Volume(Id, f32),
    Mute(Id, bool),
    /// Makes an output or input the default.
    Default(Id),
    /// Where an app plays; `None` follows the default.
    Move(Id, Option<Id>),
    MuteOnUnplug(bool),
    /// Takes a Bluetooth headset (its output) out of call mode, recording with another input (its `node.name` is looked up).
    Stereo { headset: Id, input: Id },
    Stop,
}

/// The bar's end of the thread, which ends when this is dropped.
pub struct PipeWire {
    commands: pw::channel::Sender<Command>,
}

impl PipeWire {
    pub fn start() -> std::io::Result<(PipeWire, Channel<Audio>)> {
        let (commands, receiver) = pw::channel::channel();
        let (events, channel) = channel::channel();
        std::thread::Builder::new().name("audio".into()).spawn(move || run(receiver, &events))?;
        Ok((PipeWire { commands }, channel))
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

impl Drop for PipeWire {
    fn drop(&mut self) {
        self.send(Command::Stop);
    }
}

/// Talks to PipeWire until the bar stops it, also to the next one after it went away.
fn run(mut commands: pw::channel::Receiver<Command>, events: &channel::Sender<Audio>) {
    pw::init();
    let mut wait = Duration::from_secs(1);
    loop {
        let Ok(main_loop) = pw::main_loop::MainLoopRc::new(None) else { return };
        let stopped = Rc::new(RefCell::new(false));
        let session = Session::connect(&main_loop, events);
        let attached = commands.attach(main_loop.loop_(), {
            let (main_loop, stopped, session) = (main_loop.clone(), Rc::clone(&stopped), session.as_ref().map(|(_, s)| Rc::clone(s)));
            move |command| match command {
                Command::Stop => {
                    *stopped.borrow_mut() = true;
                    main_loop.quit();
                }
                command => {
                    if let Some(session) = &session {
                        session.borrow_mut().command(&command);
                    }
                }
            }
        });
        let timer = main_loop.loop_().add_timer({
            let main_loop = main_loop.clone();
            move |_| main_loop.quit()
        });
        // Without PipeWire it only waits for the next try.
        if session.is_none() {
            timer.update_timer(Some(wait), None);
        }
        let started = Instant::now();
        main_loop.run();
        commands = attached.deattach();
        if *stopped.borrow() {
            return;
        }
        if session.is_some() {
            let _ = events.send(Audio::default());
        }
        wait = if started.elapsed() > RETRY_MAX { Duration::from_secs(1) } else { (wait * 2).min(RETRY_MAX) };
        if session.is_some() {
            // The one that replaces it takes a moment.
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

/// An object and what listens to it. The listener goes first: it unhooks itself from the object.
struct Bound<P, L> {
    _listener: L,
    proxy: P,
}

/// A connection to PipeWire.
struct Session {
    graph: Graph,
    nodes: HashMap<Id, Bound<NodeProxy, NodeListener>>,
    cards: HashMap<Id, Bound<Device, DeviceListener>>,
    /// By `metadata.name`.
    metadata: HashMap<String, (Id, Bound<Metadata, MetadataListener>)>,
    unplug: UnplugWatch,
    /// What outputs were called while their cards were there: a card that is unplugged goes before its output.
    names: HashMap<Id, String>,
    shown: Audio,
    /// Waiting for the sign that everything before it has arrived.
    syncing: bool,
    events: channel::Sender<Audio>,
    registry: pw::registry::RegistryRc,
    core: pw::core::CoreRc,
}

/// What has to live as long as the connection, but not longer: its listeners.
type Listeners = (pw::registry::Listener, pw::core::Listener);

fn owned(dict: &DictRef) -> Props {
    dict.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn object(pod: &Pod) -> Option<Object> {
    match PodDeserializer::deserialize_any_from(pod.as_bytes()).ok()?.1 {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

fn value(object: &Object, key: u32) -> Option<&Value> {
    object.properties.iter().find(|p| p.key == key).map(|p| &p.value)
}

fn int(object: &Object, key: u32) -> Option<i32> {
    match value(object, key)? {
        Value::Int(n) => Some(*n),
        Value::Id(id) => Some(id.0 as i32),
        _ => None,
    }
}

/// The value of `key` in a route's `info`: a struct of a count, then keys and values in turn.
fn route_info(object: &Object, key: &str) -> Option<String> {
    let Value::Struct(info) = value(object, spa_sys::SPA_PARAM_ROUTE_info)? else { return None };
    info.get(1..)?.as_chunks::<2>().0.iter().find_map(|pair| match pair {
        [Value::String(k), Value::String(v)] if k == key => Some(v.clone()),
        _ => None,
    })
}

fn parse_route(object: &Object) -> Option<Route> {
    Some(Route {
        index: int(object, spa_sys::SPA_PARAM_ROUTE_index)?,
        device: int(object, spa_sys::SPA_PARAM_ROUTE_device)?,
        output: int(object, spa_sys::SPA_PARAM_ROUTE_direction)? == spa_sys::SPA_DIRECTION_OUTPUT as i32,
        port: route_info(object, "port.type").unwrap_or_default(),
    })
}

fn bytes(object: Object) -> Vec<u8> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object)).expect("pod serializes").0.into_inner()
}

/// The name in `{"name": "…"}`, a default device in the metadata.
fn json_name(value: Option<&str>) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(value?).ok()?["name"].as_str().map(ToString::to_string)
}

impl Session {
    fn connect(main_loop: &pw::main_loop::MainLoopRc, events: &channel::Sender<Audio>) -> Option<(Listeners, Rc<RefCell<Session>>)> {
        // It plays nothing, so it needs no thread for sound and no realtime priority (nor complaints without RTKit).
        let quiet = pw::properties::properties! { "module.rt" => "false", "context.num-data-loops" => "0" };
        let context = pw::context::ContextRc::new(main_loop, Some(quiet)).ok()?;
        let core = context.connect_rc(None).ok()?;
        let registry = core.get_registry_rc().ok()?;
        let session = Rc::new(RefCell::new(Session {
            graph: Graph::default(),
            nodes: HashMap::new(),
            cards: HashMap::new(),
            metadata: HashMap::new(),
            unplug: UnplugWatch::default(),
            names: HashMap::new(),
            shown: Audio::default(),
            syncing: false,
            events: events.clone(),
            registry: registry.clone(),
            core: core.clone(),
        }));
        let on_global = registry
            .add_listener_local()
            .global({
                let session = Rc::downgrade(&session);
                move |global| {
                    if let Some(session) = session.upgrade() {
                        Session::global(&session, global);
                    }
                }
            })
            .global_remove({
                let session = Rc::downgrade(&session);
                move |id| {
                    if let Some(session) = session.upgrade() {
                        session.borrow_mut().gone(id);
                    }
                }
            })
            .register();
        let on_core = core
            .add_listener_local()
            .done({
                let session = Rc::downgrade(&session);
                move |id, _| {
                    if id == pw::core::PW_ID_CORE
                        && let Some(session) = session.upgrade()
                    {
                        session.borrow_mut().tell();
                    }
                }
            })
            .error({
                let main_loop = main_loop.clone();
                move |id, _, res, _| {
                    // The connection is gone. Errors of single objects come for ones that are gone already.
                    if id == pw::core::PW_ID_CORE && res == -rustix::io::Errno::PIPE.raw_os_error() {
                        main_loop.quit();
                    }
                }
            })
            .register();
        Some(((on_global, on_core), session))
    }

    /// Something changed: tells the bar once what belongs to it has arrived too.
    fn changed(&mut self) {
        if !std::mem::replace(&mut self.syncing, true) {
            let _ = self.core.sync(0);
        }
    }

    fn tell(&mut self) {
        self.syncing = false;
        let mut next = self.graph.show();
        self.unplug.apply(&self.shown, &mut next, Instant::now());
        for output in &next.outputs {
            let card = self.graph.nodes.get(&output.id).and_then(|n| n.props.get("device.id")?.parse::<Id>().ok());
            if card.is_none_or(|card| self.graph.cards.contains_key(&card)) {
                self.names.insert(output.id, output.name.clone());
            }
        }
        if next != self.shown {
            self.shown = next.clone();
            let _ = self.events.send(next);
        }
    }

    fn global(session: &Rc<RefCell<Session>>, global: &pw::registry::GlobalObject<&DictRef>) {
        let Some(props) = global.props else { return };
        let (id, class) = (global.id, props.get("media.class").unwrap_or(""));
        let weak = Rc::downgrade(session);
        let mut this = session.borrow_mut();
        match &global.type_ {
            ObjectType::Node if class.starts_with("Audio/") || (class.starts_with("Stream/") && class.ends_with("/Audio")) => {
                let Ok(node) = this.registry.bind::<NodeProxy, _>(global) else { return };
                let of_param = weak.clone();
                let listener = node
                    .add_listener_local()
                    .info(move |info| {
                        let Some(session) = weak.upgrade() else { return };
                        let mut this = session.borrow_mut();
                        let node = this.graph.nodes.entry(id).or_default();
                        let running = matches!(info.state(), NodeState::Running);
                        let mut changed = std::mem::replace(&mut node.running, running) != running;
                        if changed && !running {
                            node.stopped = Some(Instant::now());
                        }
                        if info.change_mask().contains(NodeChangeMask::PROPS)
                            && let Some(props) = info.props()
                        {
                            node.props.extend(owned(props));
                            changed = true;
                        }
                        if changed {
                            this.changed();
                        }
                    })
                    .param(move |_, _, _, _, pod| {
                        let (Some(session), Some(param)) = (of_param.upgrade(), pod.and_then(object)) else { return };
                        let mut this = session.borrow_mut();
                        let node = this.graph.nodes.entry(id).or_default();
                        if let Some(Value::Bool(muted)) = value(&param, spa_sys::SPA_PROP_mute) {
                            node.muted = *muted;
                        }
                        if let Some(Value::ValueArray(ValueArray::Float(volumes))) = value(&param, spa_sys::SPA_PROP_channelVolumes) {
                            node.volumes.clone_from(volumes);
                        }
                        this.changed();
                    })
                    .register();
                node.subscribe_params(&[ParamType::Props]);
                this.graph.nodes.entry(id).or_default().props.extend(owned(props));
                this.nodes.insert(id, Bound { _listener: listener, proxy: node });
            }
            ObjectType::Device if class == "Audio/Device" => {
                let Ok(card) = this.registry.bind::<Device, _>(global) else { return };
                let of_param = weak.clone();
                let listener = card
                    .add_listener_local()
                    .info(move |info| {
                        let Some(session) = weak.upgrade() else { return };
                        let mut this = session.borrow_mut();
                        if let Some(props) = info.props().filter(|_| info.change_mask().contains(DeviceChangeMask::PROPS)) {
                            this.graph.cards.entry(id).or_default().props.extend(owned(props));
                        }
                        // Of a card's parameters it only tells that some are new, also to who subscribed to them: routes
                        // come and go with its profile, and with what is plugged into it.
                        if info.change_mask().contains(DeviceChangeMask::PARAMS)
                            && let Some(card) = this.cards.get(&id)
                        {
                            for kind in [ParamType::Route, ParamType::EnumProfile] {
                                card.proxy.enum_params(0, Some(kind), 0, u32::MAX);
                            }
                        }
                        this.changed();
                    })
                    .param(move |_, kind, _, _, pod| {
                        let (Some(session), Some(param)) = (of_param.upgrade(), pod.and_then(object)) else { return };
                        let mut this = session.borrow_mut();
                        let card = this.graph.cards.entry(id).or_default();
                        if kind == ParamType::Route {
                            if let Some(route) = parse_route(&param) {
                                card.routes.retain(|r| (r.device, r.output) != (route.device, route.output));
                                card.routes.push(route);
                            }
                        } else if let (Some(index), Some(Value::String(name))) =
                            (int(&param, spa_sys::SPA_PARAM_PROFILE_index), value(&param, spa_sys::SPA_PARAM_PROFILE_name))
                        {
                            card.profiles.retain(|(i, _)| *i != index);
                            card.profiles.push((index, name.clone()));
                        }
                        this.changed();
                    })
                    .register();
                this.graph.cards.entry(id).or_default().props.extend(owned(props));
                this.cards.insert(id, Bound { _listener: listener, proxy: card });
            }
            ObjectType::Metadata => {
                let Some(name) = props.get("metadata.name") else { return };
                if !["default", "sm-settings", "persistent-sm-settings"].contains(&name) {
                    return;
                }
                let Ok(metadata) = this.registry.bind::<Metadata, _>(global) else { return };
                let of = name.to_string();
                let listener = metadata
                    .add_listener_local()
                    .property(move |subject, key, _, value| {
                        if let Some(session) = weak.upgrade() {
                            session.borrow_mut().property(&of, subject, key, value);
                        }
                        0
                    })
                    .register();
                this.metadata.insert(name.to_string(), (id, Bound { _listener: listener, proxy: metadata }));
            }
            _ => return,
        }
        this.changed();
    }

    /// A change of metadata; without a key everything about the subject is gone.
    fn property(&mut self, metadata: &str, subject: Id, key: Option<&str>, value: Option<&str>) {
        match (metadata, key) {
            ("default", Some("default.audio.sink")) => self.graph.default_output = json_name(value),
            ("default", Some("default.audio.source")) => self.graph.default_input = json_name(value),
            ("default", Some("target.object")) => match value {
                Some(target) => drop(self.graph.targets.insert(subject, json_name(value).unwrap_or_else(|| target.trim_matches('"').into()))),
                None => drop(self.graph.targets.remove(&subject)),
            },
            ("default", None) => drop(self.graph.targets.remove(&subject)),
            ("sm-settings", Some(key)) if MUTE_SETTINGS.contains(&key) => match value {
                Some(value) => drop(self.graph.mute_settings.insert(key.to_string(), value == "true")),
                None => drop(self.graph.mute_settings.remove(key)),
            },
            _ => return,
        }
        self.changed();
    }

    fn gone(&mut self, id: Id) {
        if let Some(node) = self.graph.nodes.remove(&id)
            && let Some(name) = self.names.remove(&id)
        {
            self.unplug.removed(name, &node, Instant::now());
        }
        self.graph.cards.remove(&id);
        self.graph.targets.remove(&id);
        self.nodes.remove(&id);
        self.cards.remove(&id);
        self.metadata.retain(|_, (metadata, _)| *metadata != id);
        self.changed();
    }

    // ----- what the bar asks for -----

    fn command(&mut self, command: &Command) {
        match *command {
            Command::Volume(id, volume) => {
                let Some(node) = self.graph.nodes.get(&id) else { return };
                let volumes = Value::ValueArray(ValueArray::Float(channel_volumes(&node.volumes, volume)));
                let mut props = vec![Property::new(spa_sys::SPA_PROP_channelVolumes, volumes)];
                // Who turns it up wants to hear it.
                if node.muted {
                    props.push(Property::new(spa_sys::SPA_PROP_mute, Value::Bool(false)));
                }
                self.set_props(id, props);
            }
            Command::Mute(id, muted) => self.set_props(id, vec![Property::new(spa_sys::SPA_PROP_mute, Value::Bool(muted))]),
            Command::Default(id) => {
                let Some(node) = self.graph.nodes.get(&id) else { return };
                let name = node.props.get("node.name").cloned().unwrap_or_default();
                let output = node.props.get("media.class").is_some_and(|c| c.starts_with("Audio/Sink"));
                let key = if output { "default.configured.audio.sink" } else { "default.configured.audio.source" };
                let value = serde_json::json!({ "name": name }).to_string();
                self.set_metadata("default", 0, key, "Spa:String:JSON", &value);
            }
            Command::Move(stream, output) => {
                let node = output.and_then(|id| Some((id, self.graph.nodes.get(&id)?)));
                let serial = node.and_then(|(_, n)| n.props.get("object.serial").cloned()).unwrap_or_else(|| "-1".into());
                let id = node.map_or_else(|| "-1".into(), |(id, _)| id.to_string());
                // As pipewire-pulse does it.
                self.set_metadata("default", stream, "target.node", "Spa:Id", &id);
                self.set_metadata("default", stream, "target.object", "Spa:Id", &serial);
            }
            Command::MuteOnUnplug(on) => {
                let value = if on { "true" } else { "false" };
                for key in MUTE_SETTINGS.into_iter().filter(|key| self.graph.mute_settings.contains_key(*key)) {
                    // At once, and for the next WirePlumber.
                    for metadata in ["sm-settings", "persistent-sm-settings"] {
                        self.set_metadata(metadata, 0, key, "Spa:String:JSON", value);
                    }
                }
            }
            Command::Stereo { headset, input } => {
                self.command(&Command::Default(input));
                let card = self.graph.nodes.get(&headset).and_then(|n| n.props.get("device.id")?.parse::<Id>().ok());
                let Some((id, card)) = card.and_then(|id| Some((id, self.graph.cards.get(&id)?))) else { return };
                let Some(profile) = card.profiles.iter().find(|(_, name)| name.starts_with("a2dp-sink")) else { return };
                let object = Object {
                    type_: spa_sys::SPA_TYPE_OBJECT_ParamProfile,
                    id: spa_sys::SPA_PARAM_Profile,
                    properties: vec![
                        Property::new(spa_sys::SPA_PARAM_PROFILE_index, Value::Int(profile.0)),
                        Property::new(spa_sys::SPA_PARAM_PROFILE_save, Value::Bool(true)),
                    ],
                };
                self.set_card_param(id, ParamType::Profile, object);
            }
            Command::Stop => {}
        }
    }

    fn set_metadata(&self, name: &str, subject: Id, key: &str, type_: &str, value: &str) {
        if let Some((_, metadata)) = self.metadata.get(name) {
            metadata.proxy.set_property(subject, key, Some(type_), Some(value));
        }
    }

    fn set_card_param(&self, card: Id, kind: ParamType, object: Object) {
        let bytes = bytes(object);
        if let (Some(card), Some(pod)) = (self.cards.get(&card), Pod::from_bytes(&bytes)) {
            card.proxy.set_param(kind, 0, pod);
        }
    }

    /// Volume and mute of a node: on the route it has on a sound card, or on itself.
    fn set_props(&self, id: Id, properties: Vec<Property>) {
        let Some(node) = self.graph.nodes.get(&id) else { return };
        let props = Object { type_: spa_sys::SPA_TYPE_OBJECT_Props, id: spa_sys::SPA_PARAM_Props, properties };
        if let Some((card, route)) = self.graph.route(node) {
            let props = Object { id: spa_sys::SPA_PARAM_Route, ..props };
            let object = Object {
                type_: spa_sys::SPA_TYPE_OBJECT_ParamRoute,
                id: spa_sys::SPA_PARAM_Route,
                properties: vec![
                    Property::new(spa_sys::SPA_PARAM_ROUTE_index, Value::Int(route.index)),
                    Property::new(spa_sys::SPA_PARAM_ROUTE_direction, Value::Id(SpaId(if route.output { spa_sys::SPA_DIRECTION_OUTPUT } else { spa_sys::SPA_DIRECTION_INPUT }))),
                    Property::new(spa_sys::SPA_PARAM_ROUTE_device, Value::Int(route.device)),
                    Property::new(spa_sys::SPA_PARAM_ROUTE_props, Value::Object(props)),
                    Property::new(spa_sys::SPA_PARAM_ROUTE_save, Value::Bool(true)),
                ],
            };
            return self.set_card_param(card, ParamType::Route, object);
        }
        let bytes = bytes(props);
        if let (Some(node), Some(pod)) = (self.nodes.get(&id), Pod::from_bytes(&bytes)) {
            node.proxy.set_param(ParamType::Props, 0, pod);
        }
    }
}
