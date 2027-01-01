//! What the panel says, row by row, for the state of things. No places and no drawing: see [`super::layout`].

use ri3_ipc::reply::DesktopState;

use super::super::audio::{self, Audio, Device, Id, Stream, Switch};
use super::super::bluetooth::{Answer, Ask, Bluetooth, Kind as PeerKind, Peer};
use super::super::icons::Icon;
use super::super::network::{AccessPoint, Failure, Link, Network, Security, possible_password};
use super::super::pipewire::Command as Sound;
use super::super::system_bus::{Command as Bus, Session};
use super::super::tailscale::{self, Change, Refusal, State as TailscaleState, Tailscale};

/// Everything the controls know.
#[derive(Debug, Default)]
pub struct Model {
    pub audio: Audio,
    /// `None` without NetworkManager.
    pub network: Option<Network>,
    pub bluetooth: Option<Bluetooth>,
    pub tailscale: Option<Tailscale>,
    pub desktop: DesktopState,
}

/// A part of the panel that can be folded out. One at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Section {
    /// Settings of the outputs.
    Outputs,
    /// Where an app plays.
    Route(Id),
    Ethernet,
    Wifi,
    Bluetooth,
    /// Looking for new Bluetooth devices.
    Pairing,
    Tailscale,
    Power,
}

/// Ends the session, one way or another: asked for twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    LogOut,
    Restart,
    PowerOff,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    WifiPassword(String),
    Pin { digits: bool },
}

/// A text field. There is at most one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub purpose: Purpose,
    pub text: String,
    /// Readable, not only dots.
    pub shown: bool,
}

/// What the panel remembers while it is open.
#[derive(Debug, Default)]
pub struct Ui {
    pub open: Option<Section>,
    pub field: Option<Field>,
    pub leaving: Option<Leave>,
    /// Apps that have played since the panel opened. They keep their rows when they stop, so that nothing moves away under
    /// the pointer.
    pub streams: Vec<Id>,
    /// The networks around in the order they first had.
    pub networks: Vec<String>,
    /// They are as they are now, not as when the panel was open the last time.
    pub networks_fresh: bool,
    pub all_networks: bool,
    pub copied: bool,
    /// Something that did not work.
    pub message: Option<String>,
    /// Tailscale was not switched, and why. Also from the last time the panel was open.
    pub refused: Option<Refusal>,
    /// Waiting for polkit.
    pub asking: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Sound(Sound),
    /// Unmutes what WirePlumber muted.
    Unmute(Vec<Id>),
    Bus(Bus),
    Tailscale(Change),
    /// A command of ri3.
    Ri3(&'static str),
    StopCast(u64),
    Fold(Section),
    /// Asks for the password of a network.
    Password(String),
    ShowPassword,
    Submit,
    CancelField,
    AllNetworks,
    Copy(String),
    Browse(String),
    Session(Session),
    Leave(Leave),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Slider {
    pub id: Id,
    /// 1 is 100 %.
    pub volume: f32,
    pub muted: bool,
    /// In the accent color: in use.
    pub hot: bool,
}

/// What stands at the right of a row.
#[derive(Debug, Clone, PartialEq)]
pub enum Tail {
    Text(String),
    Switch(bool, Action),
    /// A small button with what is chosen.
    Chip(String, Action),
    Button { text: String, strong: bool, action: Action },
    Icon(Icon, Action),
    Arrow(bool),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    pub icon: Option<Icon>,
    /// The icon is in the accent color, and a click on it does something of its own.
    pub icon_hot: bool,
    pub icon_action: Option<Action>,
    /// 0 for the edge of the panel, 1 for what belongs to the row above.
    pub indent: u8,
    pub name: String,
    pub detail: String,
    /// In use: bold, with the accent at its edge.
    pub chosen: bool,
    /// Grey, like what is not in use.
    pub dim: bool,
    pub tail: Vec<Tail>,
    pub slider: Option<Slider>,
    /// A click or Enter.
    pub action: Option<Action>,
    /// Space: the switch or mute of the row.
    pub toggle: Option<Action>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Button {
    pub key: String,
    pub icon: Option<Icon>,
    pub text: String,
    pub on: bool,
    /// Asks whether the user is sure.
    pub strong: bool,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Heading { text: String, note: String, warn: bool, tail: Vec<Tail>, action: Option<Action>, toggle: Option<Action> },
    Item(Item),
    /// An explanation in small grey letters.
    Text(String),
    Buttons(Vec<Button>),
    Field { text: String, tail: Vec<Tail> },
    Line,
}

/// One row. The key stays the same while its contents change.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: String,
    pub part: Part,
}

fn row(key: impl Into<String>, part: Part) -> Row {
    Row { key: key.into(), part }
}

pub fn percent(volume: f32) -> String {
    format!("{}%", (volume * 100.0).round() as i32)
}

pub fn output_icon(device: &Device) -> Icon {
    match (device.kind, device.muted) {
        (audio::Kind::Headphones, true) => Icon::HeadphonesMuted,
        (audio::Kind::Headphones, false) => Icon::Headphones,
        (_, true) => Icon::SpeakerMuted,
        _ if device.volume > 0.5 => Icon::Speaker,
        _ => Icon::SpeakerLow,
    }
}

fn kind_icon(kind: audio::Kind) -> Icon {
    match kind {
        audio::Kind::Speaker => Icon::Speaker,
        audio::Kind::Headphones => Icon::Headphones,
        audio::Kind::Monitor => Icon::Monitor,
        audio::Kind::Digital => Icon::Digital,
        audio::Kind::Microphone => Icon::Microphone,
        audio::Kind::Webcam => Icon::Webcam,
        audio::Kind::LineIn => Icon::LineIn,
    }
}

fn full_name(device: &Device) -> String {
    if device.detail.is_empty() { device.name.clone() } else { format!("{} {}", device.name, device.detail) }
}

/// How many networks are listed before the user asks for all.
const FEW_NETWORKS: usize = 6;

pub fn rows(model: &Model, ui: &Ui) -> Vec<Row> {
    let mut rows = Vec::new();
    if let Some(message) = &ui.message {
        let item = Item { icon: Some(Icon::Warning), icon_hot: true, name: message.clone(), ..Item::default() };
        rows.push(row("message", Part::Item(item)));
    }
    for cast in &model.desktop.casts {
        let stop = Tail::Button { text: "Stop".into(), strong: false, action: Action::StopCast(cast.id) };
        let item = Item {
            icon: Some(Icon::Monitor),
            icon_hot: true,
            name: format!("Sharing {}", cast.what),
            tail: vec![stop],
            toggle: Some(Action::StopCast(cast.id)),
            ..Item::default()
        };
        rows.push(row(format!("cast {}", cast.id), Part::Item(item)));
    }
    sound(model, ui, &mut rows);
    let before = rows.len();
    network(model, ui, &mut rows);
    bluetooth(model, ui, &mut rows);
    tailscale_rows(model, ui, &mut rows);
    if rows.len() > before && before > 0 {
        rows.insert(before, row("line", Part::Line));
    }
    session(model, ui, &mut rows);
    rows
}

fn sound(model: &Model, ui: &Ui, rows: &mut Vec<Row>) {
    let audio = &model.audio;
    if let Some(output) = audio.output().or(audio.outputs.first()) {
        let open = ui.open == Some(Section::Outputs);
        let mute = Action::Sound(Sound::Mute(output.id, !output.muted));
        let mut tail = vec![Tail::Icon(output_icon(output), mute.clone())];
        let mut note = String::new();
        if let Some(unplugged) = &audio.unplugged {
            note = format!("muted: {} disconnected", unplugged.name);
            tail.insert(0, Tail::Button { text: "Unmute".into(), strong: true, action: Action::Unmute(unplugged.muted.clone()) });
        }
        if audio.mute_on_unplug.is_some() {
            tail.push(Tail::Arrow(open));
        }
        let action = audio.mute_on_unplug.map(|_| Action::Fold(Section::Outputs));
        rows.push(row("outputs", Part::Heading { text: "Output".into(), warn: !note.is_empty(), note, tail, action, toggle: Some(mute) }));
        for device in &audio.outputs {
            device_row(device, rows);
            if device.call_mode && let Some(input) = audio.other_input(device) {
                let stereo = Action::Sound(Sound::Stereo { headset: device.id, input: input.id });
                let text = format!("Use {}, back to stereo", input.name);
                rows.push(row(format!("stereo {}", device.id), Part::Buttons(vec![Button {
                    key: format!("stereo {}", device.id), icon: None, text, on: false, strong: true, action: stereo,
                }])));
            }
        }
        if let (true, Some(state)) = (open, audio.mute_on_unplug) {
            let icon = match state {
                Switch::On => Icon::Check(true),
                Switch::Off => Icon::Check(false),
                Switch::Mixed => Icon::CheckMixed,
            };
            let action = Some(Action::Sound(Sound::MuteOnUnplug(state != Switch::On)));
            let item = Item {
                icon: Some(icon),
                name: "Mute all outputs when headphones disconnect".into(),
                toggle: action.clone(),
                action,
                ..Item::default()
            };
            rows.push(row("mute on unplug", Part::Item(item)));
        }
    }
    if let Some(input) = audio.input().or(audio.inputs.first()) {
        let mute = Action::Sound(Sound::Mute(input.id, !input.muted));
        let icon = if input.muted { Icon::MicrophoneMuted } else { Icon::Microphone };
        let note = match audio.listeners.as_slice() {
            [] => String::new(),
            [app] => format!("{app} is listening"),
            apps => format!("{} are listening", apps.join(", ")),
        };
        let tail = vec![Tail::Icon(icon, mute.clone())];
        rows.push(row("inputs", Part::Heading { text: "Input".into(), warn: !note.is_empty(), note, tail, action: None, toggle: Some(mute) }));
        for device in &audio.inputs {
            device_row(device, rows);
        }
    }
    let streams: Vec<&Stream> = audio.streams.iter().filter(|s| s.playing || ui.streams.contains(&s.id)).collect();
    if streams.is_empty() {
        return;
    }
    let heading = Part::Heading { text: "Playing now".into(), note: String::new(), warn: false, tail: Vec::new(), action: None, toggle: None };
    rows.push(row("streams", heading));
    for stream in streams {
        let open = ui.open == Some(Section::Route(stream.id));
        let fold = Action::Fold(Section::Route(stream.id));
        let mute = Action::Sound(Sound::Mute(stream.id, !stream.muted));
        let target = stream.output.and_then(|id| audio.outputs.iter().find(|d| d.id == id));
        let mut tail = Vec::new();
        if audio.outputs.len() > 1 {
            tail.push(Tail::Chip(target.map_or_else(|| "default".into(), full_name), fold.clone()));
        }
        let item = Item {
            icon: Some(if stream.muted { Icon::SpeakerMuted } else { Icon::SpeakerLow }),
            icon_action: Some(mute.clone()),
            name: stream.app.clone(),
            detail: if stream.playing { stream.title.clone() } else { "stopped".into() },
            dim: !stream.playing,
            slider: Some(Slider { id: stream.id, volume: stream.volume, muted: stream.muted, hot: stream.playing }),
            action: (!tail.is_empty()).then_some(fold),
            tail,
            toggle: Some(mute),
            ..Item::default()
        };
        rows.push(row(format!("stream {}", stream.id), Part::Item(item)));
        if !open {
            continue;
        }
        let choices = std::iter::once((None, "Default output".to_string())).chain(audio.outputs.iter().map(|d| (Some(d.id), full_name(d))));
        for (id, name) in choices {
            let item = Item {
                icon: Some(Icon::Radio(stream.output == id)),
                indent: 1,
                name,
                dim: stream.output != id,
                action: Some(Action::Sound(Sound::Move(stream.id, id))),
                ..Item::default()
            };
            rows.push(row(format!("route {} {}", stream.id, id.unwrap_or(0)), Part::Item(item)));
        }
    }
}

fn device_row(device: &Device, rows: &mut Vec<Row>) {
    let detail = if device.call_mode { "call mode, worse sound".to_string() } else { device.detail.clone() };
    let item = Item {
        icon: Some(kind_icon(device.kind)),
        name: device.name.clone(),
        detail,
        chosen: device.default,
        dim: !device.default,
        slider: Some(Slider { id: device.id, volume: device.volume, muted: device.muted, hot: device.default }),
        action: Some(Action::Sound(Sound::Default(device.id))),
        toggle: Some(Action::Sound(Sound::Mute(device.id, !device.muted))),
        ..Item::default()
    };
    rows.push(row(format!("device {}", device.id), Part::Item(item)));
}

fn network(model: &Model, ui: &Ui, rows: &mut Vec<Row>) {
    let Some(network) = &model.network else { return };
    if let Some(uri) = &network.portal {
        let open = Action::Browse(uri.clone());
        let item = Item {
            icon: Some(Icon::Warning),
            icon_hot: true,
            name: "This network wants a sign-in".into(),
            tail: vec![Tail::Button { text: "Sign in".into(), strong: true, action: open.clone() }],
            action: Some(open),
            ..Item::default()
        };
        rows.push(row("portal", Part::Item(item)));
    }
    if let Some(wired) = &network.wired {
        let open = ui.open == Some(Section::Ethernet) && !wired.address.is_empty();
        let detail = match wired {
            w if w.connected && w.speed > 0 => format!("{} Mbit/s", w.speed),
            w if w.connected => "connected".into(),
            w if w.cable => "not connected".into(),
            _ => "no cable".into(),
        };
        let foldable = !wired.address.is_empty();
        let item = Item {
            icon: Some(Icon::Ethernet),
            icon_hot: wired.connected,
            name: "Ethernet".into(),
            detail,
            tail: if foldable { vec![Tail::Arrow(open)] } else { Vec::new() },
            action: foldable.then_some(Action::Fold(Section::Ethernet)),
            ..Item::default()
        };
        rows.push(row("ethernet", Part::Item(item)));
        if open {
            address(&wired.address, ui, rows);
        }
    }
    if let Some(wifi) = &network.wifi {
        let open = ui.open == Some(Section::Wifi);
        let detail = match (&wifi.current, wifi.enabled, wifi.blocked) {
            (_, _, true) => "switched off by a key or switch of this computer".into(),
            (_, false, _) => "off".into(),
            (Some(name), ..) if wifi.networks.iter().any(|n| n.ssid == *name && n.link == Link::Connecting) => format!("connecting to {name}"),
            (Some(name), ..) => name.clone(),
            (None, ..) => "not connected".into(),
        };
        let on = wifi.enabled && !wifi.blocked;
        let toggle = (!wifi.blocked).then_some(Action::Bus(Bus::Wifi(!wifi.enabled)));
        let mut tail: Vec<Tail> = toggle.iter().map(|action| Tail::Switch(on, action.clone())).collect();
        if on {
            tail.push(Tail::Arrow(open));
        }
        let item = Item {
            icon: Some(if on { Icon::Wifi(4) } else { Icon::WifiOff }),
            icon_hot: wifi.current.is_some(),
            name: "Wi-Fi".into(),
            detail,
            tail,
            action: on.then_some(Action::Fold(Section::Wifi)),
            toggle,
            ..Item::default()
        };
        rows.push(row("wifi", Part::Item(item)));
        if open && on {
            if !wifi.address.is_empty() {
                address(&wifi.address, ui, rows);
            }
            let mut networks: Vec<&AccessPoint> = wifi.networks.iter().collect();
            networks.sort_by_key(|n| ui.networks.iter().position(|known| *known == n.ssid).unwrap_or(usize::MAX));
            if networks.is_empty() {
                rows.push(row("no networks", Part::Text("Looking for networks…".into())));
            }
            let all = ui.all_networks || networks.len() <= FEW_NETWORKS + 1;
            let shown = if all { networks.len() } else { FEW_NETWORKS };
            for network in &networks[..shown] {
                access_point(network, ui, rows);
            }
            if !all {
                let item = Item {
                    indent: 1,
                    name: format!("{} more…", networks.len() - shown),
                    dim: true,
                    action: Some(Action::AllNetworks),
                    ..Item::default()
                };
                rows.push(row("all networks", Part::Item(item)));
            }
        }
    }
}

fn copy_button(ui: &Ui, action: Action) -> Tail {
    Tail::Button { text: if ui.copied { "Copied" } else { "Copy" }.into(), strong: false, action }
}

fn address(address: &str, ui: &Ui, rows: &mut Vec<Row>) {
    let copy = Action::Copy(address.to_string());
    let item = Item {
        indent: 1,
        name: address.to_string(),
        dim: true,
        tail: vec![copy_button(ui, copy.clone())],
        action: Some(copy),
        ..Item::default()
    };
    rows.push(row(format!("address {address}"), Part::Item(item)));
}

fn access_point(network: &AccessPoint, ui: &Ui, rows: &mut Vec<Row>) {
    let ssid = &network.ssid;
    let asked = ui.field.as_ref().filter(|f| f.purpose == Purpose::WifiPassword(ssid.clone()));
    let detail = match (network.link, network.security) {
        (Link::Connected, _) => "connected",
        (Link::Connecting, _) => "connecting…",
        (Link::Failed(Failure::Password), _) => "wrong password",
        (Link::Failed(Failure::OutOfReach), _) => "not in reach",
        (Link::Failed(Failure::NoAddress), _) => "gave no address",
        (Link::Failed(Failure::Other), _) => "did not work",
        _ if network.saved => "saved",
        (_, Security::Open) => "open",
        (_, Security::Password { .. }) => "password",
        (_, Security::Other) => "needs NetworkManager's settings",
    };
    let connect = Action::Bus(Bus::Connect { ssid: ssid.clone(), password: None });
    let action = match (network.link, network.security) {
        (Link::Connected | Link::Connecting, _) => Some(Action::Bus(Bus::Disconnect)),
        (Link::Failed(Failure::Password), Security::Password { .. }) => Some(Action::Password(ssid.clone())),
        _ if network.saved => Some(connect),
        (_, Security::Open) => Some(connect),
        (_, Security::Password { .. }) => Some(Action::Password(ssid.clone())),
        (_, Security::Other) => None,
    };
    let current = matches!(network.link, Link::Connected | Link::Connecting);
    let item = Item {
        icon: Some(Icon::Wifi(network.bars)),
        indent: 1,
        name: ssid.clone(),
        chosen: current,
        dim: !current,
        tail: vec![Tail::Text(detail.into())],
        action,
        ..Item::default()
    };
    rows.push(row(format!("network {ssid}"), Part::Item(item)));
    if let Some(field) = asked {
        let ready = possible_password(&field.text);
        let show = Tail::Button { text: if field.shown { "Hide" } else { "Show" }.into(), strong: false, action: Action::ShowPassword };
        rows.push(field_row(field, vec![show, Tail::Button { text: "Connect".into(), strong: ready, action: Action::Submit }]));
    }
}

fn field_row(field: &Field, tail: Vec<Tail>) -> Row {
    let text = if field.shown { field.text.clone() } else { "•".repeat(field.text.chars().count()) };
    row("field", Part::Field { text, tail })
}

fn peer_icon(kind: PeerKind) -> Icon {
    match kind {
        PeerKind::Audio => Icon::Headphones,
        PeerKind::Keyboard => Icon::Keyboard,
        PeerKind::Mouse => Icon::Mouse,
        PeerKind::Controller => Icon::Controller,
        PeerKind::Phone => Icon::Phone,
        PeerKind::Computer => Icon::Monitor,
        PeerKind::Other => Icon::Bluetooth,
    }
}

fn bluetooth(model: &Model, ui: &Ui, rows: &mut Vec<Row>) {
    let Some(bluetooth) = &model.bluetooth else { return };
    let pairing = ui.open == Some(Section::Pairing);
    let open = pairing || ui.open == Some(Section::Bluetooth);
    let connected: Vec<&str> = bluetooth.devices.iter().filter(|d| d.connected).map(|d| d.name.as_str()).collect();
    let toggle = Action::Bus(Bus::BluetoothPower(!bluetooth.powered));
    let mut tail = vec![Tail::Switch(bluetooth.powered, toggle.clone())];
    if bluetooth.powered {
        tail.push(Tail::Arrow(open));
    }
    let item = Item {
        icon: Some(if bluetooth.powered { Icon::Bluetooth } else { Icon::BluetoothOff }),
        icon_hot: !connected.is_empty(),
        name: "Bluetooth".into(),
        detail: match connected.as_slice() {
            _ if !bluetooth.powered => "off".into(),
            [] => "nothing connected".into(),
            names => names.join(", "),
        },
        tail,
        action: bluetooth.powered.then_some(Action::Fold(Section::Bluetooth)),
        toggle: Some(toggle),
        ..Item::default()
    };
    rows.push(row("bluetooth", Part::Item(item)));
    if !open || !bluetooth.powered {
        return;
    }
    for peer in bluetooth.devices.iter().filter(|d| d.paired) {
        let connect = Action::Bus(Bus::BluetoothConnect { device: peer.path.clone(), on: !peer.connected });
        peer_row(peer, connect, bluetooth, ui, rows);
    }
    let item = Item {
        indent: 1,
        name: "Pair a new device…".into(),
        dim: true,
        tail: vec![Tail::Arrow(pairing)],
        action: Some(Action::Fold(if pairing { Section::Bluetooth } else { Section::Pairing })),
        ..Item::default()
    };
    rows.push(row("pair", Part::Item(item)));
    if pairing {
        let mut strangers = bluetooth.devices.iter().filter(|d| !d.paired).peekable();
        if strangers.peek().is_none() {
            rows.push(row("looking", Part::Text("Looking for devices. They have to be in pairing mode.".into())));
        }
        for peer in strangers {
            peer_row(peer, Action::Bus(Bus::Pair(peer.path.clone())), bluetooth, ui, rows);
        }
    }
}

fn peer_row(peer: &Peer, action: Action, bluetooth: &Bluetooth, ui: &Ui, rows: &mut Vec<Row>) {
    let state = match peer {
        p if p.busy && p.connected => "disconnecting…".into(),
        p if p.busy => "connecting…".into(),
        Peer { failed: Some(why), .. } => why.clone(),
        Peer { connected: true, battery: Some(battery), .. } => format!("connected · {battery}%"),
        p if p.connected => "connected".into(),
        p if p.paired => "paired".into(),
        _ => "new".into(),
    };
    let item = Item {
        icon: Some(peer_icon(peer.kind)),
        indent: 1,
        name: peer.name.clone(),
        chosen: peer.connected,
        dim: !peer.connected,
        tail: vec![Tail::Text(state)],
        action: (!peer.busy).then_some(action),
        ..Item::default()
    };
    rows.push(row(format!("peer {}", peer.path), Part::Item(item)));
    let Some(question) = bluetooth.question.as_ref().filter(|q| q.device == peer.path) else { return };
    let button = |key: &str, text: &str, strong, answer| Button {
        key: key.into(), icon: None, text: text.into(), on: false, strong, action: Action::Bus(Bus::Answer(answer)),
    };
    match &question.ask {
        Ask::Confirm(number) => {
            rows.push(row("question", Part::Text(format!("Does {} show {number}?", peer.name))));
            rows.push(row("answers", Part::Buttons(vec![button("no", "No", false, Answer::No), button("yes", "Yes, pair", true, Answer::Yes)])));
        }
        Ask::Allow => {
            rows.push(row("question", Part::Text(format!("Pair with {}?", peer.name))));
            rows.push(row("answers", Part::Buttons(vec![button("no", "No", false, Answer::No), button("yes", "Yes, pair", true, Answer::Yes)])));
        }
        Ask::Show(number) => rows.push(row("question", Part::Text(format!("Type {number} on {}, then Enter.", peer.name)))),
        Ask::Pin { .. } => {
            rows.push(row("question", Part::Text(format!("The PIN of {} (often 0000):", peer.name))));
            if let Some(field) = ui.field.as_ref().filter(|f| matches!(f.purpose, Purpose::Pin { .. })) {
                let pair = Tail::Button { text: "Pair".into(), strong: !field.text.is_empty(), action: Action::Submit };
                rows.push(field_row(field, vec![pair]));
            }
        }
    }
}

fn tailscale_rows(model: &Model, ui: &Ui, rows: &mut Vec<Row>) {
    let Some(tailscale) = &model.tailscale else { return };
    let open = ui.open == Some(Section::Tailscale);
    let on = matches!(tailscale.state, TailscaleState::Connected | TailscaleState::Connecting);
    let can_switch = tailscale.state != TailscaleState::SignedOut;
    // Without the right to, the switch first asks how to get it.
    let toggle = if tailscale.allowed { Action::Tailscale(Change::Switch(!on)) } else { Action::Fold(Section::Tailscale) };
    let detail = match tailscale.state {
        _ if ui.asking => "waiting for the password",
        TailscaleState::Connected => "connected",
        TailscaleState::Connecting => "connecting…",
        TailscaleState::Off => "off",
        TailscaleState::SignedOut => "not signed in: run `tailscale up`",
    };
    let mut tail = Vec::new();
    if can_switch {
        tail.push(Tail::Switch(on, toggle.clone()));
        tail.push(Tail::Arrow(open));
    }
    let item = Item {
        icon: Some(Icon::Tailscale),
        icon_hot: tailscale.state == TailscaleState::Connected,
        name: "Tailscale".into(),
        detail: detail.into(),
        tail,
        action: can_switch.then_some(Action::Fold(Section::Tailscale)),
        toggle: can_switch.then_some(toggle),
        ..Item::default()
    };
    rows.push(row("tailscale", Part::Item(item)));
    if !open || !can_switch {
        return;
    }
    let always = "ny program you run may then change Tailscale.";
    if tailscale.allowed {
        let revoke = Some(Action::Tailscale(Change::Allow(false)));
        let item = Item {
            icon: Some(Icon::Check(true)),
            indent: 1,
            name: "Switch without a password".into(),
            action: revoke.clone(),
            toggle: revoke,
            ..Item::default()
        };
        rows.push(row("tailscale always", Part::Item(item)));
        rows.push(row("tailscale text", Part::Text(format!("A{always}"))));
        return;
    }
    match ui.refused {
        Some(Refusal::NoAgent) => {
            let command = tailscale::by_hand();
            rows.push(row("tailscale text", Part::Text("No password window here. Run this once in a terminal:".into())));
            let copy = Action::Copy(command.clone());
            let item = Item { indent: 1, name: command, tail: vec![copy_button(ui, copy.clone())], action: Some(copy), ..Item::default() };
            rows.push(row("tailscale command", Part::Item(item)));
            return;
        }
        Some(Refusal::Denied) => rows.push(row("tailscale refused", Part::Text("Not changed: the password was refused.".into()))),
        Some(Refusal::Failed) => rows.push(row("tailscale refused", Part::Text("Not changed: tailscale reported an error.".into()))),
        Some(Refusal::Cancelled) | None => rows.push(row("tailscale refused", Part::Text("Changing this needs an administrator's password.".into()))),
    }
    let button = |key: &str, text: &str, strong, action| Button { key: key.into(), icon: None, text: text.into(), on: false, strong, action };
    let once = if on { "Disconnect once…" } else { "Connect once…" };
    rows.push(row("tailscale ask", Part::Buttons(vec![
        button("tailscale once", once, true, Action::Tailscale(Change::SwitchOnce(!on))),
        button("tailscale allow", "Always allow…", false, Action::Tailscale(Change::AllowAndSwitch(!on))),
    ])));
    rows.push(row("tailscale text", Part::Text(format!("Always: a{always}"))));
}

fn session(model: &Model, ui: &Ui, rows: &mut Vec<Row>) {
    if !rows.is_empty() {
        rows.push(row("session line", Part::Line));
    }
    let open = ui.open == Some(Section::Power);
    let button = |icon, text: &str, on, action| Button { key: text.into(), icon: Some(icon), text: text.into(), on, strong: false, action };
    let mut buttons = Vec::new();
    if model.desktop.has_night_light {
        buttons.push(button(Icon::NightLight, "Night light", model.desktop.night_light.is_some(), Action::Ri3("night_light toggle")));
    }
    buttons.push(button(Icon::Awake, "Stay awake", model.desktop.stay_awake, Action::Ri3("stay_awake toggle")));
    buttons.push(button(Icon::Lock, "Lock", false, Action::Session(Session::Lock)));
    buttons.push(button(Icon::Power, "Power", open, Action::Fold(Section::Power)));
    rows.push(row("session", Part::Buttons(buttons)));
    if !open {
        return;
    }
    rows.push(row("power line", Part::Line));
    let leave = |text: &str, leave: Leave| {
        let sure = ui.leaving == Some(leave);
        let text = if sure { format!("{text}?") } else { text.to_string() };
        Button { key: format!("{leave:?}"), icon: None, text, on: false, strong: sure, action: Action::Leave(leave) }
    };
    let suspend = Button {
        key: "Suspend".into(), icon: None, text: "Suspend".into(), on: false, strong: false, action: Action::Session(Session::Suspend),
    };
    let buttons = vec![suspend, leave("Log out", Leave::LogOut), leave("Restart", Leave::Restart), leave("Power off", Leave::PowerOff)];
    rows.push(row("power", Part::Buttons(buttons)));
}

impl Ui {
    /// Takes note of what appeared while the panel is open, so that rows keep their places.
    pub fn follow(&mut self, model: &Model) {
        for stream in model.audio.streams.iter().filter(|s| s.playing) {
            if !self.streams.contains(&stream.id) {
                self.streams.push(stream.id);
            }
        }
        let networks = model.network.iter().filter_map(|n| n.wifi.as_ref()).flat_map(|w| &w.networks);
        for network in networks {
            if !self.networks.contains(&network.ssid) {
                self.networks.push(network.ssid.clone());
            }
        }
        // A PIN is asked for by the device, not by a click.
        let pin = model.bluetooth.as_ref().and_then(|b| b.question.as_ref()).and_then(|q| match q.ask {
            Ask::Pin { digits } => Some(digits),
            _ => None,
        });
        let has = self.field.as_ref().is_some_and(|f| matches!(f.purpose, Purpose::Pin { .. }));
        match pin {
            Some(digits) if !has => self.field = Some(Field { purpose: Purpose::Pin { digits }, text: String::new(), shown: true }),
            None if has => self.field = None,
            _ => {}
        }
        // A network that is connecting or gone needs no password any more.
        if let Some(Field { purpose: Purpose::WifiPassword(ssid), .. }) = &self.field {
            let wifi = model.network.as_ref().and_then(|n| n.wifi.as_ref());
            let waits = |n: &AccessPoint| n.ssid == *ssid && !matches!(n.link, Link::Connected | Link::Connecting);
            if !wifi.is_some_and(|w| w.networks.iter().any(waits)) {
                self.field = None;
            }
        }
    }
}

#[cfg(test)]
mod tests;
