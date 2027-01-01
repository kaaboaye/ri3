//! ri3's own controls at the right end of the bar: sound, network, Bluetooth and the session. One button shows the volume
//! and what else there is to tell; a click opens one panel for all of it ([`panel`]).
//!
//! What they show comes from PipeWire, NetworkManager, BlueZ, tailscaled and ri3 itself, as events: nothing is asked for
//! again and again. Each service that is not there just has no controls.

pub mod audio;
pub mod bluetooth;
pub mod icons;
pub mod network;
pub mod objects;
pub mod panel;
pub mod pipewire;
pub mod system_bus;
pub mod tailscale;

use std::time::{Duration, Instant};

use ri3_bar::paint::Rgba;
use ri3_ipc::MessageType;
use ri3_ipc::reply::{DesktopState, PanelAction};
use smithay_client_toolkit::reexports::calloop::RegistrationToken;
use smithay_client_toolkit::reexports::calloop::channel::{self, Sender};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};

use crate::app::App;
use audio::{Audio, Id};
use icons::{Icon, IconCache};
use network::Primary;
use panel::Panel;
use panel::draw::{Fonts, Palette};
use panel::view::{Model, Section, Ui, output_icon, percent};
use pipewire::{Command as Sound, PipeWire};
use system_bus::{Command as Bus, Session, SystemBus};
use tailscale::{Refusal, Watch};

/// A wheel click on the bar or a slider.
const WHEEL_STEP: f32 = 0.02;
/// How long PipeWire's word on a volume the user changes counts less than the user's: what it says meanwhile is older.
const HOLD: Duration = Duration::from_millis(400);
/// How long a screen locker may take.
const LOCK_TIME: Duration = Duration::from_secs(3);

/// A symbol in the button on the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Sharing,
    Output,
    Input,
    Network,
    Bluetooth,
}

/// How a symbol looks.
#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    pub entry: Entry,
    pub icon: Icon,
    pub text: Option<String>,
    pub look: Look,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Normal,
    /// Off or muted.
    Dim,
    /// Somebody listens or watches, or its panel is open: on the accent color.
    Live,
}

/// A volume the user is changing.
struct Held {
    id: Id,
    volume: f32,
    at: Instant,
    /// PipeWire has not been told yet.
    unsent: bool,
}

#[derive(Default)]
pub struct Controls {
    pub enabled: bool,
    pub model: Model,
    pub ui: Ui,
    pub panel: Option<Panel>,
    /// The Ctrl key is held.
    pub ctrl: bool,
    pub icons: IconCache,
    pub fonts: Option<Fonts>,
    /// What PipeWire said last, without what the user is changing.
    audio: Audio,
    held: Vec<Held>,
    sound: Option<(PipeWire, RegistrationToken)>,
    bus: Option<(SystemBus, RegistrationToken)>,
    tailscale: Option<(Sender<tailscale::Event>, RegistrationToken)>,
    /// While the panel is open.
    watch: Option<Watch>,
}

/// What the button on the bar shows: always the output with its volume, and beside it only what says something now. The
/// output is at the end, where it stays when others come and go.
pub fn symbols(model: &Model, open: bool) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    let mut add = |entry, icon, text, look| {
        // All of it is one button.
        symbols.push(Symbol { entry, icon, text, look: if open { Look::Live } else { look } });
    };
    if !model.desktop.casts.is_empty() {
        add(Entry::Sharing, Icon::Monitor, None, Look::Live);
    }
    let output = model.audio.output().or(model.audio.outputs.first());
    if let Some(bluetooth) = &model.bluetooth {
        if bluetooth.devices.iter().any(|d| d.connected) {
            add(Entry::Bluetooth, Icon::Bluetooth, None, Look::Normal);
        } else if output.is_none() && model.network.is_none() {
            // Something has to open the panel.
            add(Entry::Bluetooth, if bluetooth.powered { Icon::Bluetooth } else { Icon::BluetoothOff }, None, Look::Dim);
        }
    }
    if let Some(network) = &model.network {
        let (icon, look) = match (network.primary, &network.wifi) {
            _ if network.portal.is_some() => (Icon::Warning, Look::Normal),
            (Primary::Wifi, Some(wifi)) => (Icon::Wifi(wifi.bars), Look::Normal),
            (Primary::Wired | Primary::Wifi | Primary::Other, _) => (Icon::Ethernet, Look::Normal),
            (Primary::None, Some(wifi)) if network.wired.as_ref().is_none_or(|w| !w.cable) => {
                (if wifi.enabled && !wifi.blocked { Icon::Wifi(0) } else { Icon::WifiOff }, Look::Dim)
            }
            (Primary::None, _) => (Icon::Ethernet, Look::Dim),
        };
        // A cable that works is nothing to tell.
        let telling = network.portal.is_some() || matches!(network.primary, Primary::Wifi | Primary::None);
        if (telling || output.is_none()) && (network.wired.is_some() || network.wifi.is_some()) {
            add(Entry::Network, icon, None, look);
        }
    }
    if let Some(input) = model.audio.input().or(model.audio.inputs.first()) {
        let listened_to = !model.audio.listeners.is_empty();
        if listened_to || input.muted {
            let icon = if input.muted { Icon::MicrophoneMuted } else { Icon::Microphone };
            add(Entry::Input, icon, None, if listened_to { Look::Live } else { Look::Dim });
        }
    }
    if let Some(output) = output {
        let text = if output.muted { "mute".to_string() } else { percent(output.volume) };
        add(Entry::Output, output_icon(output), Some(text), if output.muted { Look::Dim } else { Look::Normal });
    }
    symbols
}

impl Controls {
    /// The symbols on the bar of `output`.
    pub fn symbols(&self, output: &str) -> Vec<Symbol> {
        if !self.enabled {
            return Vec::new();
        }
        // Opened with a key nothing was pressed, and the panel shows by itself.
        symbols(&self.model, self.panel.as_ref().is_some_and(|p| p.output == output && p.clicked))
    }

    pub fn send_sound(&mut self, command: Sound) {
        // The last word on it, also on a volume that was just changed.
        if let Sound::Mute(id, _) = command {
            self.flush_volumes();
            self.held.retain(|h| h.id != id);
        }
        if let Some((sound, _)) = &self.sound {
            sound.send(command);
        }
    }

    pub fn send_bus(&self, command: Bus) {
        if let Some((bus, _)) = &self.bus {
            bus.send(command);
        }
    }

    /// PipeWire's state with the user's changes that it may not know of yet.
    fn apply_held(&mut self) {
        let mut audio = self.audio.clone();
        for held in &self.held {
            let volume = |id, volume: &mut f32, muted: &mut bool| {
                if id == held.id {
                    *volume = held.volume;
                    *muted = false;
                }
            };
            audio.outputs.iter_mut().chain(&mut audio.inputs).for_each(|d| volume(d.id, &mut d.volume, &mut d.muted));
            audio.streams.iter_mut().for_each(|s| volume(s.id, &mut s.volume, &mut s.muted));
        }
        self.model.audio = audio;
    }

    /// Tells PipeWire the volumes that changed.
    pub fn flush_volumes(&mut self) {
        for held in &mut self.held {
            if std::mem::take(&mut held.unsent)
                && let Some((sound, _)) = &self.sound
            {
                sound.send(Sound::Volume(held.id, held.volume));
            }
        }
    }

    /// The volume shown of a device or app.
    pub fn volume(&self, id: Id) -> Option<f32> {
        let audio = &self.model.audio;
        let device = audio.outputs.iter().chain(&audio.inputs).find(|d| d.id == id).map(|d| d.volume);
        device.or_else(|| audio.streams.iter().find(|s| s.id == id).map(|s| s.volume))
    }
}

impl App {
    /// Starts or stops the controls to match the config, and takes its font and colors.
    pub fn update_controls(&mut self) {
        let enabled = self.config.ri3_controls;
        self.controls.icons.clear();
        self.controls.fonts = enabled.then(|| Fonts::new(&self.font));
        if std::mem::replace(&mut self.controls.enabled, enabled) == enabled {
            return self.refresh_panel();
        }
        if !enabled {
            self.close_panel();
            let sources = [
                self.controls.sound.take().map(|(_, token)| token),
                self.controls.bus.take().map(|(_, token)| token),
                self.controls.tailscale.take().map(|(_, token)| token),
            ];
            sources.into_iter().flatten().for_each(|token| self.loop_handle.remove(token));
            self.controls = Controls::default();
            return;
        }
        self.fetch_desktop();
        match PipeWire::start() {
            Ok((sound, events)) => {
                let source = self.loop_handle.insert_source(events, |event, _, app| {
                    if let channel::Event::Msg(audio) = event {
                        app.audio_changed(audio);
                    }
                });
                self.controls.sound = source.ok().map(|token| (sound, token));
            }
            Err(err) => eprintln!("ri3-bar: no sound controls: {err}"),
        }
        match SystemBus::start() {
            Ok((bus, events)) => {
                let source = self.loop_handle.insert_source(events, |event, _, app| match event {
                    channel::Event::Msg(event) => app.bus_event(event),
                    // No system bus, or it ended.
                    channel::Event::Closed => {
                        app.controls.model.network = None;
                        app.controls.model.bluetooth = None;
                        app.controls_changed();
                    }
                });
                self.controls.bus = source.ok().map(|token| (bus, token));
            }
            Err(err) => eprintln!("ri3-bar: no network and Bluetooth controls: {err}"),
        }
        let (sender, events) = tailscale::channel();
        let source = self.loop_handle.insert_source(events, |event, _, app| {
            if let channel::Event::Msg(event) = event {
                app.tailscale_event(event);
            }
        });
        self.controls.tailscale = source.ok().map(|token| (sender, token));
    }

    /// What ri3 itself has to say; also when another ri3 took over.
    pub fn fetch_desktop(&mut self) {
        if self.controls.enabled
            && let Ok(state) = self.ipc.request_json::<DesktopState>(MessageType::Ri3Desktop, b"")
        {
            self.controls.model.desktop = state;
        }
    }

    pub fn desktop_changed(&mut self, state: DesktopState) {
        self.controls.model.desktop = state;
        self.controls_changed();
    }

    /// Shows the new state: on the bars if their symbols change, and in the panel.
    fn controls_changed(&mut self) {
        let model = &self.controls.model;
        self.controls.ui.follow(model);
        self.refresh_panel();
        // `redraw` draws whole bars; most changes are only about the panel.
        let changed = self.wl.bars.iter().any(|b| b.symbols != self.controls.symbols(&b.output));
        if changed {
            self.redraw();
        }
    }

    fn audio_changed(&mut self, audio: Audio) {
        self.controls.audio = audio;
        self.controls.apply_held();
        // An output with a headset in it may be the one that was asked about.
        self.controls_changed();
    }

    fn bus_event(&mut self, event: system_bus::Event) {
        match event {
            system_bus::Event::Network(network) => {
                // The first after the panel opened: what was known before may be hours old, its order too.
                if !std::mem::replace(&mut self.controls.ui.networks_fresh, true) {
                    self.controls.ui.networks.clear();
                }
                self.controls.model.network = network;
            }
            system_bus::Event::Bluetooth(bluetooth) => self.controls.model.bluetooth = bluetooth,
            system_bus::Event::Failed(message) => {
                eprintln!("ri3-bar: {message}");
                self.controls.ui.message = Some(message);
            }
        }
        self.controls_changed();
    }

    fn tailscale_event(&mut self, event: tailscale::Event) {
        match event {
            tailscale::Event::State(state) => self.controls.model.tailscale = state,
            tailscale::Event::Done(result) => {
                let asked = std::mem::take(&mut self.controls.ui.asking);
                self.controls.ui.refused = result.err();
                // No password window came up, so the panel is what the user looks at. After one it stays closed: what was
                // refused shows the next time.
                let silent = matches!(result, Err(Refusal::NoAgent | Refusal::Failed));
                if asked && silent && self.controls.panel.is_none() {
                    self.open_panel(None, Some(Section::Tailscale), false);
                }
            }
        }
        self.controls_changed();
    }

    pub fn change_tailscale(&mut self, change: tailscale::Change) {
        let asks = matches!(change, tailscale::Change::SwitchOnce(_) | tailscale::Change::AllowAndSwitch(_) | tailscale::Change::Allow(true));
        self.controls.ui.refused = None;
        if let Some((events, _)) = &self.controls.tailscale {
            tailscale::start(change, events.clone());
        }
        if asks {
            self.controls.ui.asking = true;
            // The password window needs the keyboard, which an open panel holds.
            self.close_panel();
        }
    }

    /// While the panel is open more is looked at.
    pub fn watch_services(&mut self, on: bool) {
        self.controls.send_bus(Bus::Watch(on));
        let events = self.controls.tailscale.as_ref().filter(|_| on).map(|(events, _)| events.clone());
        self.controls.watch = events.map(Watch::start);
    }

    /// The user sets a volume. It counts at once; PipeWire hears of it now, or with the panel's next picture.
    pub fn set_volume(&mut self, id: Id, volume: f32) {
        let controls = &mut self.controls;
        controls.held.retain(|h| h.id != id);
        controls.held.push(Held { id, volume: volume.max(0.0), at: Instant::now(), unsent: true });
        controls.apply_held();
        if !controls.panel.as_ref().is_some_and(Panel::waits_for_frame) {
            controls.flush_volumes();
        }
        self.controls_changed();
        self.release_held();
    }

    /// Goes back to what PipeWire says once its word is newer than the user's.
    fn release_held(&mut self) {
        let Some(newest) = self.controls.held.iter().map(|h| h.at).max() else { return };
        let _ = self.loop_handle.insert_source(Timer::from_deadline(newest + HOLD), |_, _, app| {
            let dragged = app.controls.panel.as_ref().and_then(Panel::dragged);
            let now = Instant::now();
            let before = app.controls.held.len();
            app.controls.held.retain(|h| h.unsent || Some(h.id) == dragged || now.duration_since(h.at) < HOLD);
            if app.controls.held.len() != before {
                app.controls.apply_held();
                app.controls_changed();
            }
            TimeoutAction::Drop
        });
    }

    /// A wheel click up or down, for an output, input or app.
    pub fn turn_volume(&mut self, id: Id, up: bool) {
        let Some(now) = self.controls.volume(id) else { return };
        // To even steps, and never louder than 100 % by turning the wheel; what is louder can come down.
        let step = if up { WHEEL_STEP } else { -WHEEL_STEP };
        let next = ((now + step) / WHEEL_STEP).round() * WHEEL_STEP;
        let next = if up { next.min(now.max(1.0)) } else { next.max(0.0) };
        self.set_volume(id, next);
    }

    /// A press of X11 `button` on the button on the bar of `output`, at one of its symbols. It opens the panel wherever it is
    /// pressed; the wheel and the middle button are for the output, over the microphone for that.
    pub fn symbol_click(&mut self, output: &str, index: usize, button: u32) {
        let Some(symbol) = self.controls.symbols(output).into_iter().nth(index) else { return };
        let audio = &self.controls.model.audio;
        let device = match symbol.entry {
            Entry::Input => audio.input().or(audio.inputs.first()),
            _ => audio.output().or(audio.outputs.first()),
        };
        let device = device.map(|d| (d.id, d.muted));
        match (button, device) {
            (1 | 3, _) => self.open_panel(Some(output), None, false),
            (2, Some((id, muted))) => self.controls.send_sound(Sound::Mute(id, !muted)),
            (4 | 5, Some((id, _))) => self.turn_volume(id, button == 4),
            _ => {}
        }
    }

    /// `bar controls open|close|toggle`, usually from a key binding.
    pub fn panel_command(&mut self, action: PanelAction) {
        let open = self.controls.panel.is_some();
        match action {
            PanelAction::Close => self.close_panel(),
            PanelAction::Toggle if open => self.close_panel(),
            _ if open => {}
            _ => self.open_panel(None, None, true),
        }
    }

    /// Locks the screen through logind, as `loginctl lock-session` does, which tells swayidle or whatever locks here. Says
    /// so if nothing did.
    pub fn lock_screen(&mut self) {
        self.controls.send_bus(Bus::Session(Session::Lock));
        let _ = self.loop_handle.insert_source(Timer::from_duration(LOCK_TIME), |_, _, app| {
            if !app.controls.model.desktop.locked {
                let message = "The screen was not locked: nothing here locks it when logind asks (see \"Locking, idle and monitor power\" in \
                    ri3's docs/configuring.md).";
                eprintln!("ri3-bar: {message}");
                let _ = std::process::Command::new("i3-nagbar").args(["-t", "warning", "-m", message]).spawn();
            }
            TimeoutAction::Drop
        });
    }

    pub fn palette(&self, output: &str) -> Palette {
        Palette::new(&self.colors, self.workspaces.iter().any(|w| w.focused && w.output == output))
    }
}

/// The colors of a symbol: its background, if it has one, and its shape and text.
pub fn symbol_colors(look: Look, palette: &Palette, bar_fg: Rgba) -> (Option<Rgba>, Rgba) {
    match look {
        Look::Normal => (None, bar_fg),
        Look::Dim => (None, palette.dim),
        Look::Live => (Some(palette.accent), palette.on_accent),
    }
}

#[cfg(test)]
mod tests {
    use super::audio::{Device, Kind};
    use super::bluetooth::{Bluetooth, Kind as PeerKind, Peer};
    use super::network::{Network, Wifi, Wired};
    use super::*;
    use ri3_ipc::reply::DesktopCast;

    fn device(volume: f32, muted: bool) -> Device {
        Device { id: 1, name: "LG".into(), detail: String::new(), kind: Kind::Monitor, volume, muted, default: true, call_mode: false }
    }

    fn shown(model: &Model) -> Vec<(Entry, Icon, Option<String>, Look)> {
        symbols(model, false).into_iter().map(|s| (s.entry, s.icon, s.text, s.look)).collect()
    }

    fn entries(model: &Model) -> Vec<Entry> {
        symbols(model, false).into_iter().map(|s| s.entry).collect()
    }

    /// Everything there, and nothing going on.
    fn quiet() -> Model {
        let mut model = Model::default();
        model.audio.outputs = vec![device(0.2, false)];
        model.audio.inputs = vec![Device { kind: Kind::Microphone, ..device(1.0, false) }];
        let wired = Some(Wired { connected: true, cable: true, ..Wired::default() });
        model.network = Some(Network { primary: Primary::Wired, wired, ..Network::default() });
        model.bluetooth = Some(Bluetooth { powered: true, ..Bluetooth::default() });
        model
    }

    #[test]
    fn only_the_volume_while_there_is_nothing_to_tell() {
        assert_eq!(shown(&Model::default()), [], "nothing there, nothing shown");
        let mut model = quiet();
        assert_eq!(shown(&model), [(Entry::Output, Icon::SpeakerLow, Some("20%".into()), Look::Normal)]);
        model.audio.outputs[0].muted = true;
        assert_eq!(shown(&model), [(Entry::Output, Icon::SpeakerMuted, Some("mute".into()), Look::Dim)]);
    }

    #[test]
    fn what_goes_on_comes_before_it() {
        let mut model = quiet();
        model.audio.listeners = vec!["Chromium".into()];
        assert_eq!(shown(&model)[0], (Entry::Input, Icon::Microphone, None, Look::Live));
        model.audio.inputs[0].muted = true;
        assert_eq!(shown(&model)[0], (Entry::Input, Icon::MicrophoneMuted, None, Look::Live), "listened to, but muted");
        model.audio.listeners.clear();
        assert_eq!(shown(&model)[0], (Entry::Input, Icon::MicrophoneMuted, None, Look::Dim));
        let peer = Peer {
            path: "/d".into(), name: "Ears".into(), kind: PeerKind::Audio, paired: true, connected: true, battery: None, busy: false, failed: None,
        };
        model.bluetooth.as_mut().unwrap().devices = vec![peer];
        model.network.as_mut().unwrap().primary = Primary::None;
        model.desktop.casts = vec![DesktopCast { id: 1, what: "workspace 3".into() }];
        assert_eq!(entries(&model), [Entry::Sharing, Entry::Bluetooth, Entry::Network, Entry::Input, Entry::Output]);
        assert!(symbols(&model, true).iter().all(|s| s.look == Look::Live), "one button");
    }

    #[test]
    fn something_to_click_without_sound() {
        let mut model = quiet();
        model.audio = Audio::default();
        assert_eq!(entries(&model), [Entry::Network]);
        model.network = None;
        assert_eq!(shown(&model), [(Entry::Bluetooth, Icon::Bluetooth, None, Look::Dim)]);
    }

    #[test]
    fn wifi_symbols() {
        let icon = |wifi: Wifi, primary| {
            let network = Network { primary, wifi: Some(wifi), ..Network::default() };
            let symbol = symbols(&Model { network: Some(network), ..Model::default() }, false).remove(0);
            (symbol.icon, symbol.look)
        };
        let on = Wifi { enabled: true, bars: 3, ..Wifi::default() };
        assert_eq!(icon(on.clone(), Primary::Wifi), (Icon::Wifi(3), Look::Normal));
        assert_eq!(icon(on, Primary::None), (Icon::Wifi(0), Look::Dim));
        assert_eq!(icon(Wifi::default(), Primary::None), (Icon::WifiOff, Look::Dim));
    }

    #[test]
    fn the_users_volume_counts_more_for_a_moment() {
        let mut controls = Controls { audio: Audio { outputs: vec![device(0.2, true)], ..Audio::default() }, ..Controls::default() };
        controls.held.push(Held { id: 1, volume: 0.6, at: Instant::now(), unsent: true });
        controls.apply_held();
        assert_eq!((controls.volume(1), controls.model.audio.outputs[0].muted), (Some(0.6), false));
        controls.held.clear();
        controls.apply_held();
        assert_eq!(controls.volume(1), Some(0.2));
        assert_eq!(controls.volume(7), None);
    }
}
