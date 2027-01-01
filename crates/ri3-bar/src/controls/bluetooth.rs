//! Bluetooth as the bar shows it, made from BlueZ's objects, and the agent that answers for the user when a device is paired.

use futures_channel::{mpsc::UnboundedSender, oneshot};
use zbus::{ObjectPath, fdo, interface};

use super::objects::Objects;
use super::system_bus::Input;

pub const NAME: &str = "org.bluez";
pub const PATH: &str = "/org/bluez";
pub const ADAPTER: &str = "org.bluez.Adapter1";
pub const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";
pub const AGENT_PATH: &str = "/org/ri3/BluetoothAgent";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bluetooth {
    pub powered: bool,
    pub discovering: bool,
    /// Paired ones first.
    pub devices: Vec<Peer>,
    pub question: Option<Question>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Audio,
    Keyboard,
    Mouse,
    Controller,
    Phone,
    Computer,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub path: String,
    pub name: String,
    pub kind: Kind,
    pub paired: bool,
    pub connected: bool,
    pub battery: Option<u8>,
    pub busy: bool,
    pub failed: Option<String>,
}

/// What a device that is being paired wants to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub device: String,
    pub ask: Ask,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// Whether the other device shows the same number.
    Confirm(String),
    /// The PIN the other device shows or has in its manual; `digits` only for a number.
    Pin { digits: bool },
    /// Nothing but to type this on the other device.
    Show(String),
    /// Whether it may connect at all.
    Allow,
}

/// The user's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Yes,
    Pin(String),
    No,
}

/// The adapter in use: the first that is on, else the first.
pub fn adapter(objects: &Objects) -> Option<&str> {
    let mut adapters: Vec<_> = objects.with(ADAPTER).collect();
    adapters.sort_by_key(|(_, a)| !a.flag("Powered"));
    adapters.first().map(|(path, _)| *path)
}

fn kind(icon: &str) -> Kind {
    match icon {
        i if i.starts_with("audio") => Kind::Audio,
        "input-keyboard" => Kind::Keyboard,
        "input-mouse" | "input-tablet" => Kind::Mouse,
        "input-gaming" => Kind::Controller,
        "phone" => Kind::Phone,
        "computer" => Kind::Computer,
        _ => Kind::Other,
    }
}

/// What is going on with devices beyond what BlueZ says.
#[derive(Debug, Clone, Default)]
pub struct Work {
    /// Being connected, disconnected or paired.
    pub busy: Vec<String>,
    /// Why the last try failed, by device.
    pub failed: Vec<(String, String)>,
    pub question: Option<Question>,
}

/// `None` without an adapter.
pub fn show(objects: &Objects, work: &Work) -> Option<Bluetooth> {
    let path = adapter(objects)?;
    let adapter = objects.face(path, ADAPTER);
    let own = objects.with(DEVICE).filter(|(_, d)| d.text("Adapter") == path);
    let mut devices: Vec<Peer> = own
        .filter_map(|(path, device)| {
            let paired = device.flag("Paired");
            // Strangers without a name are not worth a row, neither are ones seen long ago.
            if !paired && (device.text("Name").is_empty() || device.int("RSSI").is_none()) {
                return None;
            }
            Some(Peer {
                path: path.to_string(),
                name: [device.text("Alias"), device.text("Address")].into_iter().find(|n| !n.is_empty()).unwrap_or("?").to_string(),
                kind: kind(device.text("Icon")),
                paired,
                connected: device.flag("Connected"),
                battery: objects.face(path, BATTERY).int("Percentage").and_then(|n| u8::try_from(n).ok()),
                busy: work.busy.iter().any(|p| p == path),
                failed: work.failed.iter().find(|(p, _)| p == path).map(|(_, why)| why.clone()),
            })
        })
        .collect();
    devices.sort_by_cached_key(|d| (!d.paired, d.name.to_lowercase(), d.path.clone()));
    Some(Bluetooth {
        powered: adapter.flag("Powered"),
        discovering: adapter.flag("Discovering"),
        devices: if adapter.flag("Powered") { devices } else { Vec::new() },
        question: work.question.clone(),
    })
}

/// An error of BlueZ in the user's words.
pub fn why(name: &str, message: &str) -> String {
    let short = match name.strip_prefix("org.bluez.Error.").unwrap_or(name) {
        "AuthenticationFailed" | "AuthenticationRejected" => "wrong PIN or refused",
        "AuthenticationCanceled" => "cancelled",
        "AuthenticationTimeout" | "ConnectionAttemptFailed" => "does not answer",
        "NotReady" => "Bluetooth is off",
        _ if message.contains("page-timeout") || message.contains("Page Timeout") || message.contains("host-down") => "not in reach",
        _ if message.contains("profile-unavailable") => "no service for it is running",
        _ if message.is_empty() => "did not work",
        _ => message,
    };
    short.to_string()
}

/// What BlueZ asks while a device is paired. Registered only while the user pairs one.
pub struct Agent {
    pub inputs: UnboundedSender<Input>,
}


impl Agent {
    async fn ask(&self, device: &ObjectPath<'_>, ask: Ask) -> fdo::Result<Answer> {
        let (answer, answered) = oneshot::channel();
        let question = Question { device: device.to_string(), ask };
        let _ = self.inputs.unbounded_send(Input::Ask(question, answer));
        match answered.await {
            Ok(Answer::No) | Err(_) => Err(fdo::Error::Failed("the user said no".into())),
            Ok(answer) => Ok(answer),
        }
    }

    fn show(&self, device: &ObjectPath<'_>, text: String) {
        let _ = self.inputs.unbounded_send(Input::Show(Question { device: device.to_string(), ask: Ask::Show(text) }));
    }
}

#[interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {}

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> fdo::Result<String> {
        match self.ask(&device, Ask::Pin { digits: false }).await? {
            Answer::Pin(pin) => Ok(pin),
            _ => Err(fdo::Error::Failed("no PIN".into())),
        }
    }

    fn display_pin_code(&self, device: ObjectPath<'_>, pin: String) {
        self.show(&device, pin);
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> fdo::Result<u32> {
        match self.ask(&device, Ask::Pin { digits: true }).await? {
            Answer::Pin(pin) => pin.parse().map_err(|_| fdo::Error::Failed("not a number".into())),
            _ => Err(fdo::Error::Failed("no number".into())),
        }
    }

    fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, _entered: u16) {
        self.show(&device, format!("{passkey:06}"));
    }

    async fn request_confirmation(&self, device: ObjectPath<'_>, passkey: u32) -> fdo::Result<()> {
        let number = format!("{passkey:06}");
        self.ask(&device, Ask::Confirm(format!("{} {}", &number[..3], &number[3..]))).await.map(drop)
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> fdo::Result<()> {
        self.ask(&device, Ask::Allow).await.map(drop)
    }

    /// Services of a device the user is pairing.
    fn authorize_service(&self, _device: ObjectPath<'_>, _uuid: String) {}

    fn cancel(&self) {
        let _ = self.inputs.unbounded_send(Input::Cancelled);
    }
}

#[cfg(test)]
mod tests {
    use super::super::objects::Val;
    use super::*;

    #[test]
    fn devices_and_strangers() {
        let text = |s: &str| Val::Text(s.into());
        let mut o = Objects::default();
        assert_eq!(show(&o, &Work::default()), None);
        o.put("/hci0", ADAPTER, &[("Powered", Val::Bool(false))]);
        o.put("/hci1", ADAPTER, &[("Powered", Val::Bool(true))]);
        let device = |o: &mut Objects, path: &str, name: &str, more: &[(&str, Val)]| {
            o.put(path, DEVICE, &[&[("Adapter", text("/hci1")), ("Alias", text(name)), ("Name", text(name))], more].concat());
        };
        device(&mut o, "/pad", "Pad", &[("Paired", Val::Bool(true)), ("Icon", text("input-gaming"))]);
        device(&mut o, "/ears", "Ears", &[("Paired", Val::Bool(true)), ("Connected", Val::Bool(true)), ("Icon", text("audio-headset"))]);
        o.put("/ears", "org.bluez.Battery1", &[("Percentage", Val::Int(80))]);
        o.put("/ears", DEVICE, &[("Adapter", text("/hci1")), ("Alias", text("Ears")), ("Paired", Val::Bool(true)), ("Connected", Val::Bool(true)), ("Icon", text("audio-headset"))]);
        device(&mut o, "/new", "Speaker", &[("RSSI", Val::Int(-50))]);
        device(&mut o, "/old", "Seen once", &[]);
        device(&mut o, "/nameless", "", &[("RSSI", Val::Int(-50))]);
        o.put("/else", DEVICE, &[("Adapter", text("/hci0")), ("Alias", text("Elsewhere")), ("Paired", Val::Bool(true))]);
        let work = Work { busy: vec!["/pad".into()], failed: vec![("/new".into(), "does not answer".into())], question: None };
        let bluetooth = show(&o, &work).unwrap();
        let list: Vec<_> = bluetooth.devices.iter().map(|d| (d.name.as_str(), d.kind, d.connected, d.battery, d.busy)).collect();
        assert_eq!(list, [
            ("Ears", Kind::Audio, true, Some(80), false),
            ("Pad", Kind::Controller, false, None, true),
            ("Speaker", Kind::Other, false, None, false),
        ]);
        assert_eq!(bluetooth.devices[2].failed.as_deref(), Some("does not answer"));
        o.put("/hci1", ADAPTER, &[("Powered", Val::Bool(false))]);
        assert_eq!(adapter(&o), Some("/hci0"));
    }

    #[test]
    fn errors_in_words() {
        assert_eq!(why("org.bluez.Error.Failed", "br-connection-page-timeout"), "not in reach");
        assert_eq!(why("org.bluez.Error.AuthenticationFailed", ""), "wrong PIN or refused");
        assert_eq!(why("org.bluez.Error.Failed", ""), "did not work");
    }
}
