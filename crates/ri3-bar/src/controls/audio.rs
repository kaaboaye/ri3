//! Sound as the bar shows it: outputs, inputs and what plays, made from what PipeWire's nodes, cards and WirePlumber's
//! metadata say. Without PipeWire itself ([`super::pipewire`]), so that it can be tested.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// A PipeWire node or card, by its global id.
pub type Id = u32;
pub type Props = HashMap<String, String>;

/// Everything the bar shows of it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Audio {
    pub outputs: Vec<Device>,
    pub inputs: Vec<Device>,
    pub streams: Vec<Stream>,
    /// The apps that listen to an input now.
    pub listeners: Vec<String>,
    /// WirePlumber's "mute when a playing device is disconnected": `None` where it cannot do that.
    pub mute_on_unplug: Option<Switch>,
    pub unplugged: Option<Unplugged>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    Off,
    On,
    /// On for some kinds of devices only.
    Mixed,
}

/// Outputs WirePlumber muted because one that played is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unplugged {
    pub name: String,
    pub muted: Vec<Id>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Speaker,
    Headphones,
    Monitor,
    Digital,
    Microphone,
    Webcam,
    LineIn,
}

/// A sink or source.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub id: Id,
    pub name: String,
    /// What tells it apart from other devices of that name: a port of the sound card.
    pub detail: String,
    pub kind: Kind,
    /// As the user sees it: 1 is 100 %, and it may be more.
    pub volume: f32,
    pub muted: bool,
    /// What plays (or records) without a choice of its own uses it.
    pub default: bool,
    /// A Bluetooth headset in call mode: its microphone works, its sound is bad.
    pub call_mode: bool,
}

/// An app that plays.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    pub id: Id,
    pub app: String,
    /// What it plays, if it says.
    pub title: String,
    pub volume: f32,
    pub muted: bool,
    pub playing: bool,
    /// The output chosen for it; `None` follows the default.
    pub output: Option<Id>,
}

/// What is known of a node.
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub props: Props,
    pub running: bool,
    /// When it stopped running.
    pub stopped: Option<Instant>,
    /// Linear, one per channel, as PipeWire has them.
    pub volumes: Vec<f32>,
    pub muted: bool,
}

/// A route of a sound card: what a node of it is plugged into.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Route {
    pub index: i32,
    /// The card's number for the node, `card.profile.device`.
    pub device: i32,
    pub output: bool,
    pub port: String,
}

#[derive(Debug, Clone, Default)]
pub struct Card {
    pub props: Props,
    pub routes: Vec<Route>,
    /// The profiles of a Bluetooth headset: index and name.
    pub profiles: Vec<(i32, String)>,
}

#[derive(Debug, Default)]
pub struct Graph {
    pub nodes: BTreeMap<Id, Node>,
    pub cards: BTreeMap<Id, Card>,
    /// `node.name` of the default sink and source.
    pub default_output: Option<String>,
    pub default_input: Option<String>,
    /// What streams were moved to, as WirePlumber has it: an `object.serial` or a `node.name`.
    pub targets: HashMap<Id, String>,
    /// WirePlumber's settings for muting, as far as it has them.
    pub mute_settings: BTreeMap<String, bool>,
}

/// From PipeWire's linear volumes to what users see, like PulseAudio's cubic scale. The loudest channel counts.
pub fn shown_volume(channels: &[f32]) -> f32 {
    channels.iter().copied().fold(0.0, f32::max).cbrt()
}

/// The channels' new volumes for `shown`, keeping the balance between them.
pub fn channel_volumes(channels: &[f32], shown: f32) -> Vec<f32> {
    let linear = shown.max(0.0).powi(3);
    let loudest = channels.iter().copied().fold(0.0, f32::max);
    if loudest <= f32::EPSILON {
        return vec![linear; channels.len().max(1)];
    }
    channels.iter().map(|v| v / loudest * linear).collect()
}

fn get<'a>(props: &'a Props, key: &str) -> &'a str {
    props.get(key).map_or("", String::as_str)
}

fn is(props: &Props, key: &str) -> bool {
    matches!(get(props, key), "true" | "1")
}

/// `PipeWire ALSA [mpv]` → `mpv`.
fn app_name(props: &Props) -> String {
    let name = ["application.name", "node.description", "node.name"].map(|key| get(props, key));
    let name = name.into_iter().find(|n| !n.is_empty()).unwrap_or("?");
    let inner = name.strip_prefix("PipeWire ALSA [").and_then(|n| n.strip_suffix(']'));
    inner.unwrap_or(name).to_string()
}

/// What a stream plays, unless it only says that it plays.
fn title(props: &Props, app: &str) -> String {
    const SAY_NOTHING: [&str; 7] =
        ["playback", "alsa playback", "audio stream", "audiostream", "playstream", "audio-src", "output"];
    let title = get(props, "media.name");
    let lower = title.to_lowercase();
    if SAY_NOTHING.contains(&lower.as_str()) || title.eq_ignore_ascii_case(app) { String::new() } else { title.to_string() }
}

/// Loopbacks, echo cancellers and volume meters are not apps.
fn is_app(props: &Props) -> bool {
    !props.contains_key("node.link-group") && !is(props, "stream.monitor")
}

impl Graph {
    pub fn route(&self, node: &Node) -> Option<(Id, &Route)> {
        let card: Id = get(&node.props, "device.id").parse().ok()?;
        let device: i32 = get(&node.props, "card.profile.device").parse().ok()?;
        let output = get(&node.props, "media.class").starts_with("Audio/Sink");
        let route = self.cards.get(&card)?.routes.iter().find(|r| r.device == device && r.output == output)?;
        Some((card, route))
    }

    fn device(&self, id: Id, node: &Node, default: Option<&str>) -> Device {
        let p = &node.props;
        let output = get(p, "media.class").starts_with("Audio/Sink");
        let card = get(p, "device.id").parse().ok().and_then(|id: Id| self.cards.get(&id));
        let port = self.route(node).map_or("", |(_, r)| r.port.as_str());
        let bluetooth = get(p, "device.api") == "bluez5";
        let form = [p, card.map_or(p, |c| &c.props)].map(|p| get(p, "device.form-factor"));
        let form = form.into_iter().find(|f| !f.is_empty()).unwrap_or("");
        let description = get(p, "node.description");
        let (nick, card_name) = (get(p, "node.nick"), card.map_or("", |c| get(&c.props, "device.description")));
        let is_monitor = port == "hdmi" || get(p, "device.profile.name").starts_with("hdmi");
        let port_name = match port {
            "spdif" => "S/PDIF",
            "headphones" => "headphones",
            "headset" => "headset",
            "speaker" => "speakers",
            "line" if output => "line out",
            "line" => "line in",
            "mic" => "microphone",
            _ => "",
        };
        // A monitor is known by its own name, a card's only output by the card's.
        let (name, detail) = if is_monitor && !nick.is_empty() {
            (nick, "")
        } else if !card_name.is_empty() {
            let siblings = self.nodes.iter().filter(|(other, n)| {
                **other != id && get(&n.props, "device.id") == get(p, "device.id") && get(&n.props, "media.class") == get(p, "media.class")
            });
            let ambiguous = form == "internal" || siblings.count() > 0;
            (card_name, if ambiguous { port_name } else { "" })
        } else {
            (if description.is_empty() { get(p, "node.name") } else { description }, "")
        };
        let kind = match (output, port) {
            (true, _) if is_monitor => Kind::Monitor,
            (true, "headphones" | "headset") => Kind::Headphones,
            (true, _) if matches!(form, "headphone" | "headset" | "hands-free") => Kind::Headphones,
            (true, "spdif") => Kind::Digital,
            (true, _) => Kind::Speaker,
            (false, _) if form == "webcam" => Kind::Webcam,
            (false, "line") => Kind::LineIn,
            (false, _) => Kind::Microphone,
        };
        Device {
            id,
            name: name.to_string(),
            detail: detail.to_string(),
            kind,
            volume: shown_volume(&node.volumes),
            muted: node.muted,
            default: default == Some(get(p, "node.name")),
            call_mode: bluetooth && output && get(p, "api.bluez5.profile").starts_with("headset"),
        }
    }

    /// Devices in an order that stays when one is unplugged and comes back.
    fn devices(&self, class: &str, default: Option<&str>) -> Vec<Device> {
        let nodes = self.nodes.iter().filter(|(_, n)| {
            let c = get(&n.props, "media.class");
            (c == class || c.strip_prefix(class).is_some_and(|rest| rest.starts_with('/'))) && !n.volumes.is_empty()
        });
        let mut devices: Vec<(&str, Device)> =
            nodes.map(|(&id, n)| (get(&n.props, "node.name"), self.device(id, n, default))).collect();
        devices.sort_by_cached_key(|(node, d)| (d.name.to_lowercase(), d.detail.clone(), node.to_string()));
        devices.into_iter().map(|(_, d)| d).collect()
    }

    /// The sink a target of a stream means.
    fn target(&self, target: &str) -> Option<Id> {
        let mut nodes = self.nodes.iter();
        nodes.find(|(_, n)| get(&n.props, "object.serial") == target || get(&n.props, "node.name") == target).map(|(&id, _)| id)
    }

    pub fn show(&self) -> Audio {
        let streams = |class: &'static str| {
            self.nodes.iter().filter(move |(_, n)| get(&n.props, "media.class") == class && is_app(&n.props))
        };
        let mut playing: Vec<Stream> = streams("Stream/Output/Audio")
            .filter(|(_, n)| !n.volumes.is_empty())
            .map(|(&id, n)| {
                let app = app_name(&n.props);
                Stream {
                    id,
                    title: title(&n.props, &app),
                    app,
                    volume: shown_volume(&n.volumes),
                    muted: n.muted,
                    playing: n.running,
                    output: self.targets.get(&id).and_then(|t| self.target(t)),
                }
            })
            .collect();
        playing.sort_by_cached_key(|s| (s.app.to_lowercase(), s.id));
        let recording = streams("Stream/Input/Audio").filter(|(_, n)| n.running && !is(&n.props, "stream.capture.sink"));
        let mut listeners: Vec<String> = recording.map(|(_, n)| app_name(&n.props)).collect();
        listeners.sort();
        listeners.dedup();
        let (on, all) = (self.mute_settings.values().filter(|on| **on).count(), self.mute_settings.len());
        Audio {
            outputs: self.devices("Audio/Sink", self.default_output.as_deref()),
            inputs: self.devices("Audio/Source", self.default_input.as_deref()),
            streams: playing,
            listeners,
            mute_on_unplug: (all > 0).then_some(if on == 0 { Switch::Off } else if on == all { Switch::On } else { Switch::Mixed }),
            unplugged: None,
        }
    }
}

impl Audio {
    pub fn output(&self) -> Option<&Device> {
        self.outputs.iter().find(|d| d.default)
    }

    pub fn input(&self) -> Option<&Device> {
        self.inputs.iter().find(|d| d.default)
    }

    /// An input that is no Bluetooth headset, for a headset that should play well again.
    pub fn other_input(&self, headset: &Device) -> Option<&Device> {
        self.inputs.iter().find(|d| d.name != headset.name && d.kind != Kind::LineIn)
    }
}

/// How long after an output is gone WirePlumber's muting of the others is seen as its doing.
const SOON: Duration = Duration::from_secs(2);

/// Watches for outputs WirePlumber mutes when one that played goes away, to say why it is silent now.
#[derive(Debug, Default)]
pub struct UnplugWatch {
    /// The output that went away while it played.
    gone: Option<(String, Instant)>,
    notice: Option<Unplugged>,
}

impl UnplugWatch {
    /// An output went away. One that is unplugged while it plays may stop a moment before.
    pub fn removed(&mut self, name: String, node: &Node, now: Instant) {
        if node.running || node.stopped.is_some_and(|at| now.duration_since(at) < SOON) {
            self.gone = Some((name, now));
        }
    }

    /// Adds the notice to what is shown next, after `before`. It goes once none of the outputs is muted any more.
    pub fn apply(&mut self, before: &Audio, next: &mut Audio, now: Instant) {
        let muted = |audio: &Audio, id| audio.outputs.iter().any(|d| d.id == id && d.muted);
        self.gone.take_if(|(_, at)| now.duration_since(*at) > SOON);
        if let Some((name, _)) = self.gone.as_ref().filter(|_| matches!(next.mute_on_unplug, Some(Switch::On | Switch::Mixed))) {
            let newly = next.outputs.iter().filter(|d| d.muted && before.outputs.iter().any(|b| b.id == d.id && !b.muted));
            for device in newly {
                let notice = self.notice.get_or_insert_with(|| Unplugged { name: name.clone(), muted: Vec::new() });
                if !notice.muted.contains(&device.id) {
                    notice.name.clone_from(name);
                    notice.muted.push(device.id);
                }
            }
        }
        if let Some(notice) = &mut self.notice {
            notice.muted.retain(|id| muted(next, *id));
        }
        self.notice.take_if(|n| n.muted.is_empty());
        next.unplugged.clone_from(&self.notice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(list: &[(&str, &str)]) -> Props {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn node(list: &[(&str, &str)], volume: f32) -> Node {
        Node { props: props(list), running: false, stopped: None, volumes: vec![volume, volume], muted: false }
    }

    /// The developer's computer: a monitor, a USB card and the built-in one.
    fn desk() -> Graph {
        let mut graph = Graph::default();
        let card = |name: &str, form: &str, routes: &[(i32, i32, bool, &str)]| Card {
            props: props(&[("device.description", name), ("device.form-factor", form)]),
            routes: routes.iter().map(|&(index, device, output, port)| Route { index, device, output, port: port.into() }).collect(),
            profiles: Vec::new(),
        };
        graph.cards.insert(49, card("Navi 21/23 HDMI/DP Audio Controller", "", &[(4, 18, true, "hdmi")]));
        graph.cards.insert(50, card("HD Pro Webcam C920", "webcam", &[(0, 0, false, "mic")]));
        graph.cards.insert(51, card("Built-in Audio", "internal", &[(5, 6, true, "spdif")]));
        graph.cards.insert(76, card("Sound BlasterX G1", "", &[(0, 0, false, "mic"), (2, 4, true, "speaker")]));
        let sink = |name: &str, nick: &str, card: &str, device: &str, profile: &str, volume| {
            let class = ("media.class", "Audio/Sink");
            node(&[class, ("node.name", name), ("node.nick", nick), ("device.id", card), ("card.profile.device", device),
                ("device.profile.name", profile), ("object.serial", &format!("{card}0"))], volume)
        };
        graph.nodes.insert(43, sink("hdmi", "LG HDR 4K", "49", "18", "hdmi-stereo-extra4", 0.008));
        graph.nodes.insert(46, sink("spdif", "ALC897 Digital", "51", "6", "iec958-stereo", 0.064));
        graph.nodes.insert(81, sink("g1", "Sound BlasterX G1", "76", "4", "analog-stereo", 0.064));
        graph.nodes.insert(34, node(&[("media.class", "Audio/Source"), ("node.name", "c920"), ("device.id", "50"), ("card.profile.device", "0")], 1.0));
        graph.default_output = Some("hdmi".into());
        graph.default_input = Some("c920".into());
        graph
    }

    #[test]
    fn names_kinds_and_volumes() {
        let audio = desk().show();
        let outputs: Vec<_> = audio.outputs.iter().map(|d| (d.name.as_str(), d.detail.as_str(), d.kind, d.default)).collect();
        assert_eq!(outputs, [
            ("Built-in Audio", "S/PDIF", Kind::Digital, false),
            ("LG HDR 4K", "", Kind::Monitor, true),
            ("Sound BlasterX G1", "", Kind::Speaker, false),
        ]);
        let percent: Vec<_> = audio.outputs.iter().map(|d| (d.volume * 100.0).round() as i32).collect();
        assert_eq!(percent, [40, 20, 40]);
        assert_eq!((audio.inputs[0].name.as_str(), audio.inputs[0].kind), ("HD Pro Webcam C920", Kind::Webcam));
        assert_eq!(audio.mute_on_unplug, None);
    }

    #[test]
    fn a_device_without_a_card_or_volume() {
        let mut graph = Graph::default();
        graph.nodes.insert(1, node(&[("media.class", "Audio/Sink/Virtual"), ("node.name", "null"), ("node.description", "Null Output")], 1.0));
        graph.nodes.insert(2, Node { volumes: Vec::new(), ..node(&[("media.class", "Audio/Sink"), ("node.name", "new")], 0.0) });
        graph.nodes.insert(3, node(&[("media.class", "Audio/SinkLike"), ("node.name", "other")], 1.0));
        let names: Vec<_> = graph.show().outputs.into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["Null Output"], "one without its volume yet comes later");
    }

    #[test]
    fn volumes_keep_the_balance() {
        assert_eq!(channel_volumes(&[1.0, 0.5], 1.0), [1.0, 0.5]);
        let half = channel_volumes(&[1.0, 0.5], 0.5);
        assert!((half[0] - 0.125).abs() < 1e-6 && (half[1] - 0.0625).abs() < 1e-6);
        assert_eq!(channel_volumes(&[0.0, 0.0], 1.0), [1.0, 1.0], "from silence");
        assert!((shown_volume(&channel_volumes(&[0.3, 0.2], 0.42)) - 0.42).abs() < 1e-5);
        assert_eq!(shown_volume(&[]), 0.0);
    }

    #[test]
    fn apps_that_play_and_listen() {
        let mut graph = desk();
        let stream = |class: &str, list: &[(&str, &str)], running| Node {
            running,
            ..node(&[&[("media.class", class)], list].concat(), 1.0)
        };
        let out = "Stream/Output/Audio";
        graph.nodes.insert(90, stream(out, &[("application.name", "PipeWire ALSA [ttser]"), ("media.name", "ALSA Playback")], true));
        graph.nodes.insert(91, stream(out, &[("application.name", "Chromium"), ("media.name", "Some song")], false));
        graph.nodes.insert(92, stream(out, &[("application.name", "echo-cancel"), ("node.link-group", "x")], true));
        let input = "Stream/Input/Audio";
        graph.nodes.insert(93, stream(input, &[("application.name", "Chromium")], true));
        graph.nodes.insert(94, stream(input, &[("application.name", "pavucontrol"), ("stream.monitor", "true")], true));
        graph.nodes.insert(95, stream(input, &[("application.name", "OBS"), ("stream.capture.sink", "true")], true));
        graph.nodes.insert(96, stream(input, &[("application.name", "Zoom")], false));
        graph.targets.insert(90, "760".into());
        graph.targets.insert(91, "-1".into());
        let audio = graph.show();
        let streams: Vec<_> = audio.streams.iter().map(|s| (s.app.as_str(), s.title.as_str(), s.playing, s.output)).collect();
        assert_eq!(streams, [("Chromium", "Some song", false, None), ("ttser", "", true, Some(81))]);
        assert_eq!(audio.listeners, ["Chromium"]);
    }

    #[test]
    fn headsets_in_call_mode() {
        let mut graph = desk();
        let headset = [("node.description", "WH-1000"), ("device.api", "bluez5"), ("device.form-factor", "headset")];
        graph.nodes.insert(70, node(&[&[("media.class", "Audio/Sink"), ("api.bluez5.profile", "headset-head-unit")], &headset[..]].concat(), 1.0));
        graph.nodes.insert(71, node(&[&[("media.class", "Audio/Source")], &headset[..]].concat(), 1.0));
        let audio = graph.show();
        let device = audio.outputs.iter().find(|d| d.id == 70).unwrap();
        assert!(device.call_mode && device.kind == Kind::Headphones);
        assert_eq!(audio.other_input(device).map(|d| d.id), Some(34));
    }

    #[test]
    fn says_why_everything_is_muted() {
        let mut graph = desk();
        graph.mute_settings = [("alsa".to_string(), true), ("bluetooth".to_string(), false)].into();
        let now = Instant::now();
        let mut watch = UnplugWatch::default();
        let before = graph.show();
        assert_eq!(before.mute_on_unplug, Some(Switch::Mixed));
        let gone = Node { stopped: Some(now), ..graph.nodes.remove(&81).unwrap() };
        watch.removed("Sound BlasterX G1".into(), &gone, now + Duration::from_millis(100));
        graph.nodes.get_mut(&43).unwrap().muted = true;
        let mut next = graph.show();
        watch.apply(&before, &mut next, now + Duration::from_millis(200));
        assert_eq!(next.unplugged, Some(Unplugged { name: "Sound BlasterX G1".into(), muted: vec![43] }));
        // It stays until the output plays again, and a mute by hand later has no notice.
        let shown = next.clone();
        watch.apply(&shown, &mut next, now + Duration::from_secs(60));
        assert!(next.unplugged.is_some());
        graph.nodes.get_mut(&43).unwrap().muted = false;
        let mut next = graph.show();
        watch.apply(&shown, &mut next, now + Duration::from_secs(61));
        assert_eq!(next.unplugged, None);
        let shown = next.clone();
        graph.nodes.get_mut(&46).unwrap().muted = true;
        let mut next = graph.show();
        watch.apply(&shown, &mut next, now + Duration::from_secs(62));
        assert_eq!(next.unplugged, None);
    }

    #[test]
    fn one_that_did_not_play_is_no_reason() {
        let mut graph = desk();
        graph.mute_settings = [("alsa".to_string(), true)].into();
        let (now, mut watch, before) = (Instant::now(), UnplugWatch::default(), graph.show());
        watch.removed("Sound BlasterX G1".into(), &graph.nodes.remove(&81).unwrap(), now);
        graph.nodes.get_mut(&43).unwrap().muted = true;
        let mut next = graph.show();
        watch.apply(&before, &mut next, now);
        assert_eq!(next.unplugged, None);
    }
}
