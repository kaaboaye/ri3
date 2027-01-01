use super::super::super::audio::{Kind, Unplugged};
use super::super::super::bluetooth::Question;
use super::super::super::network::{Primary, Wifi, Wired};
use super::*;
use ri3_ipc::reply::DesktopCast;

fn device(id: Id, name: &str, default: bool) -> Device {
    Device { id, name: name.into(), detail: String::new(), kind: Kind::Speaker, volume: 0.4, muted: false, default, call_mode: false }
}

fn stream(id: Id, app: &str, playing: bool) -> Stream {
    Stream { id, app: app.into(), title: String::new(), volume: 1.0, muted: false, playing, output: None }
}

fn point(ssid: &str, security: Security, saved: bool, link: Link) -> AccessPoint {
    AccessPoint { ssid: ssid.into(), bars: 3, security, saved, link }
}

fn desk() -> Model {
    let mut model = Model::default();
    model.audio.outputs = vec![device(1, "LG", true), device(2, "G1", false)];
    model.audio.inputs = vec![Device { kind: Kind::Microphone, ..device(3, "Webcam", true) }];
    model.audio.mute_on_unplug = Some(Switch::Off);
    let wpa = Security::Password { wpa3_only: false };
    let networks = vec![point("Home", wpa, true, Link::Idle), point("Cafe", Security::Open, false, Link::Idle), point("Next door", wpa, false, Link::Idle)];
    model.network = Some(Network {
        primary: Primary::Wired,
        wired: Some(Wired { connected: true, cable: true, speed: 1000, address: "192.168.0.2".into() }),
        wifi: Some(Wifi { enabled: true, networks, ..Wifi::default() }),
        portal: None,
    });
    model.bluetooth = Some(Bluetooth { powered: true, ..Bluetooth::default() });
    model.tailscale = Some(Tailscale { state: TailscaleState::Connected, allowed: false });
    model
}

fn keys(model: &Model, ui: &Ui) -> Vec<String> {
    rows(model, ui).into_iter().map(|r| r.key).collect()
}

fn item(model: &Model, ui: &Ui, key: &str) -> Item {
    match rows(model, ui).into_iter().find(|r| r.key == key).map(|r| r.part) {
        Some(Part::Item(item)) => item,
        other => panic!("{key}: {other:?}"),
    }
}

fn heading(model: &Model, ui: &Ui, key: &str) -> (String, Vec<Tail>) {
    match rows(model, ui).into_iter().find(|r| r.key == key).map(|r| r.part) {
        Some(Part::Heading { note, tail, .. }) => (note, tail),
        other => panic!("{key}: {other:?}"),
    }
}

#[test]
fn the_order_of_things() {
    let mut model = desk();
    model.audio.streams = vec![stream(9, "mpv", true)];
    assert_eq!(keys(&model, &Ui::default()), [
        "outputs", "device 1", "device 2", "inputs", "device 3", "streams", "stream 9", "line", "ethernet", "wifi", "bluetooth", "tailscale",
        "session line", "session",
    ]);
    assert_eq!(keys(&Model::default(), &Ui::default()), ["session"], "only what there is");
}

#[test]
fn stopped_apps_stay_while_the_panel_is_open() {
    let mut model = desk();
    model.audio.streams = vec![stream(9, "mpv", true), stream(8, "idle", false)];
    let mut ui = Ui::default();
    ui.follow(&model);
    model.audio.streams[0].playing = false;
    ui.follow(&model);
    let shown = item(&model, &ui, "stream 9");
    assert_eq!((shown.detail.as_str(), shown.dim), ("stopped", true));
    assert!(!keys(&model, &ui).contains(&"stream 8".to_string()), "it has not played since");
    assert!(!keys(&model, &Ui::default()).contains(&"stream 9".to_string()));
}

#[test]
fn where_an_app_plays() {
    let mut model = desk();
    model.audio.streams = vec![Stream { output: Some(2), ..stream(9, "mpv", true) }];
    let ui = Ui { open: Some(Section::Route(9)), ..Ui::default() };
    assert_eq!(item(&model, &ui, "stream 9").tail, [Tail::Chip("G1".into(), Action::Fold(Section::Route(9)))]);
    assert_eq!(item(&model, &ui, "route 9 2").icon, Some(Icon::Radio(true)));
    assert_eq!(item(&model, &ui, "route 9 0").action, Some(Action::Sound(Sound::Move(9, None))));
}

#[test]
fn muted_by_an_unplugged_device() {
    let mut model = desk();
    let ui = Ui { open: Some(Section::Outputs), ..Ui::default() };
    assert_eq!(item(&model, &ui, "mute on unplug").icon, Some(Icon::Check(false)));
    model.audio.mute_on_unplug = Some(Switch::Mixed);
    assert_eq!(item(&model, &ui, "mute on unplug").action, Some(Action::Sound(Sound::MuteOnUnplug(true))));
    model.audio.unplugged = Some(Unplugged { name: "Ears".into(), muted: vec![1] });
    let (note, tail) = heading(&model, &Ui::default(), "outputs");
    assert_eq!(note, "muted: Ears disconnected");
    assert!(tail.contains(&Tail::Button { text: "Unmute".into(), strong: true, action: Action::Unmute(vec![1]) }));
    model.audio.mute_on_unplug = None;
    assert!(!keys(&model, &ui).contains(&"mute on unplug".to_string()), "an older WirePlumber");
}

#[test]
fn somebody_listens_or_watches() {
    let mut model = desk();
    model.audio.listeners = vec!["Chromium".into()];
    assert_eq!(heading(&model, &Ui::default(), "inputs").0, "Chromium is listening");
    model.desktop.casts = vec![DesktopCast { id: 4, what: "workspace 3".into() }];
    let cast = item(&model, &Ui::default(), "cast 4");
    assert_eq!((cast.name.as_str(), cast.toggle), ("Sharing workspace 3", Some(Action::StopCast(4))));
}

#[test]
fn a_headset_in_call_mode() {
    let mut model = desk();
    model.audio.outputs.push(Device { call_mode: true, ..device(7, "Ears", false) });
    assert_eq!(item(&model, &Ui::default(), "device 7").detail, "call mode, worse sound");
    let stereo = rows(&model, &Ui::default()).into_iter().find(|r| r.key == "stereo 7").map(|r| r.part);
    let Some(Part::Buttons(buttons)) = stereo else { panic!("{stereo:?}") };
    assert_eq!((buttons[0].text.as_str(), &buttons[0].action), ("Use Webcam, back to stereo", &Action::Sound(Sound::Stereo { headset: 7, input: 3 })));
}

#[test]
fn what_a_click_on_a_network_does() {
    let mut model = desk();
    let ui = Ui { open: Some(Section::Wifi), ..Ui::default() };
    let connect = |ssid: &str| Some(Action::Bus(Bus::Connect { ssid: ssid.into(), password: None }));
    assert_eq!(item(&model, &ui, "network Home").action, connect("Home"));
    assert_eq!(item(&model, &ui, "network Cafe").action, connect("Cafe"));
    assert_eq!(item(&model, &ui, "network Next door").action, Some(Action::Password("Next door".into())));
    let networks = &mut model.network.as_mut().unwrap().wifi.as_mut().unwrap().networks;
    networks[0].link = Link::Failed(Failure::Password);
    networks[1].link = Link::Connected;
    networks[2].security = Security::Other;
    let home = item(&model, &ui, "network Home");
    assert_eq!((home.tail, home.action), (vec![Tail::Text("wrong password".into())], Some(Action::Password("Home".into()))));
    assert_eq!(item(&model, &ui, "network Cafe").action, Some(Action::Bus(Bus::Disconnect)));
    assert_eq!(item(&model, &ui, "network Next door").action, None);
}

#[test]
fn a_password_in_its_place() {
    let mut model = desk();
    let field = Field { purpose: Purpose::WifiPassword("Next door".into()), text: "secret".into(), shown: false };
    let mut ui = Ui { open: Some(Section::Wifi), field: Some(field), ..Ui::default() };
    let found = rows(&model, &ui);
    let at = found.iter().position(|r| r.key == "field").unwrap();
    assert_eq!(found[at - 1].key, "network Next door");
    let Part::Field { text, tail } = &found[at].part else { panic!() };
    assert_eq!(text, "••••••");
    assert!(matches!(&tail[1], Tail::Button { strong: false, .. }), "too short to be one");
    ui.follow(&model);
    assert!(ui.field.is_some());
    model.network.as_mut().unwrap().wifi.as_mut().unwrap().networks[2].link = Link::Connecting;
    ui.follow(&model);
    assert!(ui.field.is_none());
}

#[test]
fn many_networks() {
    let mut model = desk();
    let many = (0..12).map(|i| point(&format!("n{i:02}"), Security::Open, false, Link::Idle)).collect();
    model.network.as_mut().unwrap().wifi.as_mut().unwrap().networks = many;
    let mut ui = Ui { open: Some(Section::Wifi), ..Ui::default() };
    assert_eq!(item(&model, &ui, "all networks").name, "6 more…");
    ui.all_networks = true;
    assert_eq!(keys(&model, &ui).iter().filter(|k| k.starts_with("network ")).count(), 12);
    // They keep their places when their strength changes.
    ui.follow(&model);
    model.network.as_mut().unwrap().wifi.as_mut().unwrap().networks.reverse();
    let first = keys(&model, &ui).into_iter().find(|k| k.starts_with("network "));
    assert_eq!(first.as_deref(), Some("network n00"));
}

#[test]
fn pairing_asks_below_its_device() {
    let mut model = desk();
    let peer = Peer { path: "/d".into(), name: "Ears".into(), kind: PeerKind::Audio, paired: false, connected: false, battery: None, busy: true, failed: None };
    let bluetooth = model.bluetooth.as_mut().unwrap();
    bluetooth.devices = vec![peer];
    let mut ui = Ui { open: Some(Section::Pairing), ..Ui::default() };
    assert_eq!(item(&model, &ui, "peer /d").action, None, "busy");
    let ask = |model: &mut Model, ask| model.bluetooth.as_mut().unwrap().question = Some(Question { device: "/d".into(), ask });
    ask(&mut model, Ask::Confirm("482 916".into()));
    let text = rows(&model, &ui).into_iter().find(|r| r.key == "question").map(|r| r.part);
    assert_eq!(text, Some(Part::Text("Does Ears show 482 916?".into())));
    ask(&mut model, Ask::Pin { digits: true });
    ui.follow(&model);
    assert!(keys(&model, &ui).contains(&"field".to_string()));
    model.bluetooth.as_mut().unwrap().question = None;
    ui.follow(&model);
    assert!(ui.field.is_none());
}

#[test]
fn tailscale_without_the_right_to() {
    let mut model = desk();
    let mut ui = Ui::default();
    let row = item(&model, &ui, "tailscale");
    assert_eq!((row.detail.as_str(), row.toggle), ("connected", Some(Action::Fold(Section::Tailscale))), "the switch asks first");
    ui.open = Some(Section::Tailscale);
    let buttons = |model: &Model, ui: &Ui| match rows(model, ui).into_iter().find(|r| r.key == "tailscale ask").map(|r| r.part) {
        Some(Part::Buttons(buttons)) => buttons.into_iter().map(|b| (b.text, b.action)).collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    assert_eq!(buttons(&model, &ui), [
        ("Disconnect once…".to_string(), Action::Tailscale(Change::SwitchOnce(false))),
        ("Always allow…".to_string(), Action::Tailscale(Change::AllowAndSwitch(false))),
    ]);
    model.tailscale = Some(Tailscale { state: TailscaleState::Off, allowed: false });
    assert_eq!(buttons(&model, &ui)[0].0, "Connect once…");
    ui.refused = Some(Refusal::NoAgent);
    assert!(buttons(&model, &ui).is_empty());
    assert!(item(&model, &ui, "tailscale command").name.starts_with("sudo tailscale set --operator="));
    model.tailscale = Some(Tailscale { state: TailscaleState::Off, allowed: true });
    assert_eq!(item(&model, &ui, "tailscale").toggle, Some(Action::Tailscale(Change::Switch(true))));
    assert_eq!(item(&model, &ui, "tailscale always").action, Some(Action::Tailscale(Change::Allow(false))));
}

#[test]
fn leaving_is_asked_twice() {
    let mut ui = Ui { open: Some(Section::Power), ..Ui::default() };
    let texts = |ui: &Ui| match rows(&desk(), ui).into_iter().find(|r| r.key == "power").map(|r| r.part) {
        Some(Part::Buttons(buttons)) => buttons.into_iter().map(|b| (b.text, b.strong)).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    let plain = |t: &str| (t.to_string(), false);
    assert_eq!(texts(&ui), [plain("Suspend"), plain("Log out"), plain("Restart"), plain("Power off")]);
    ui.leaving = Some(Leave::Restart);
    assert_eq!(texts(&ui)[2], ("Restart?".to_string(), true));
}
