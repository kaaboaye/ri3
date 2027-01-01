//! The network as the bar shows it, made from NetworkManager's objects.

use std::collections::HashMap;

use zbus::Variant;

use super::objects::{Face, Objects, Val};

pub const NAME: &str = "org.freedesktop.NetworkManager";
pub const PATH: &str = "/org/freedesktop/NetworkManager";
pub const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
pub const WIRED: &str = "org.freedesktop.NetworkManager.Device.Wired";
pub const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
pub const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
pub const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
pub const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const IP4: &str = "org.freedesktop.NetworkManager.IP4Config";

/// `NMDeviceState`.
const UNMANAGED: i64 = 10;
const UNAVAILABLE: i64 = 20;
const DISCONNECTED: i64 = 30;
const ACTIVATED: i64 = 100;
pub const FAILED: i64 = 120;
/// `NM_CONNECTIVITY_PORTAL`.
const PORTAL: i64 = 2;

/// What the connection to the internet goes over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Primary {
    #[default]
    None,
    Wired,
    Wifi,
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Network {
    pub primary: Primary,
    pub wired: Option<Wired>,
    pub wifi: Option<Wifi>,
    /// The network wants a sign-in on a web page; where to open it.
    pub portal: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wired {
    pub connected: bool,
    pub cable: bool,
    /// In Mbit/s.
    pub speed: i64,
    pub address: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wifi {
    pub enabled: bool,
    /// Off by a switch or key of the computer.
    pub blocked: bool,
    pub networks: Vec<AccessPoint>,
    /// The name of the network it is connected to or connecting to.
    pub current: Option<String>,
    pub address: String,
    /// Bars of the network it is on, 0 to 4.
    pub bars: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Open,
    /// WPA with a password, WPA3 only, or both.
    Password { wpa3_only: bool },
    /// Needs more than a password (companies, universities, or too old): set up with NetworkManager's own tools.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Idle,
    Connecting,
    Connected,
    Failed(Failure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The password is wrong or missing.
    Password,
    OutOfReach,
    NoAddress,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessPoint {
    pub ssid: String,
    pub bars: u8,
    pub security: Security,
    pub saved: bool,
    pub link: Link,
}

/// A saved network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    pub ssid: String,
}

/// The last connection the user asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attempt {
    pub ssid: String,
    /// Made for this attempt: a wrong password is not kept.
    pub new_profile: Option<String>,
    pub failed: Option<Failure>,
}

/// `NMDeviceStateReason` of a failed connection.
pub fn failure(reason: i64) -> Failure {
    match reason {
        // No secrets, and what a wrong password looks like to wpa_supplicant.
        7..=11 => Failure::Password,
        53 => Failure::OutOfReach,
        5 | 6 | 15..=17 => Failure::NoAddress,
        _ => Failure::Other,
    }
}

fn bars(strength: i64) -> u8 {
    match strength {
        80.. => 4,
        55..80 => 3,
        30..55 => 2,
        5..30 => 1,
        _ => 0,
    }
}

fn security(ap: Face) -> Security {
    let (privacy, wpa) = (ap.int("Flags").unwrap_or(0) & 1, ap.int("WpaFlags").unwrap_or(0) | ap.int("RsnFlags").unwrap_or(0));
    let (psk, sae, owe) = (wpa & 0x100 != 0, wpa & 0x400 != 0, wpa & 0x1800 != 0);
    match () {
        () if psk || sae => Security::Password { wpa3_only: !psk },
        () if wpa & 0x200 != 0 || (privacy != 0 && !owe) => Security::Other,
        () => Security::Open,
    }
}

fn address(objects: &Objects, device: Face) -> String {
    let data = objects.face(device.text("Ip4Config"), IP4);
    let first = data.list("AddressData").first();
    first.and_then(|v| if let Val::Dict(d) = v { Some(Face::of(d).text("address").to_string()) } else { None }).unwrap_or_default()
}

/// The Wi-Fi card in use.
pub fn wifi_device(objects: &Objects) -> Option<&str> {
    let managed = |path: &&str| objects.face(path, DEVICE).int("State").is_some_and(|s| s != UNMANAGED);
    objects.with(WIRELESS).map(|(path, _)| path).find(managed)
}

/// The access point with the best signal of a network.
pub fn best_access_point<'a>(objects: &'a Objects, device: &str, ssid: &str) -> Option<(&'a str, Security)> {
    let paths = objects.face(device, WIRELESS).texts("AccessPoints");
    let points = paths.map(|path| (path, objects.face(path, ACCESS_POINT)));
    let named = points.filter(|(_, ap)| String::from_utf8_lossy(&ap.bytes("Ssid")) == ssid);
    named.max_by_key(|(_, ap)| ap.int("Strength").unwrap_or(0)).map(|(path, ap)| (path, security(ap)))
}

fn wifi(objects: &Objects, profiles: &HashMap<String, Profile>, attempt: Option<&Attempt>) -> Option<Wifi> {
    let manager = objects.face(PATH, NAME);
    let path = wifi_device(objects)?;
    let (device, radio) = (objects.face(path, DEVICE), objects.face(path, WIRELESS));
    let state = device.int("State").unwrap_or(0);
    let active = objects.face(radio.text("ActiveAccessPoint"), ACCESS_POINT);
    let mut wifi = Wifi {
        enabled: manager.flag("WirelessEnabled"),
        blocked: !manager.flag("WirelessHardwareEnabled"),
        address: if state == ACTIVATED { address(objects, device) } else { String::new() },
        ..Wifi::default()
    };
    if !wifi.enabled || wifi.blocked {
        return Some(wifi);
    }
    if state > DISCONNECTED && state <= ACTIVATED {
        let profile = profiles.get(objects.face(device.text("ActiveConnection"), ACTIVE).text("Connection"));
        let name = Some(String::from_utf8_lossy(&active.bytes("Ssid")).into_owned()).filter(|n| !n.is_empty());
        wifi.current = name.or_else(|| profile.map(|p| p.ssid.clone()));
        wifi.bars = bars(active.int("Strength").unwrap_or(0));
    }
    for ap in radio.texts("AccessPoints").map(|path| objects.face(path, ACCESS_POINT)).filter(|ap| ap.exists()) {
        let ssid = String::from_utf8_lossy(&ap.bytes("Ssid")).into_owned();
        // Hidden networks do not say their name.
        if ssid.trim_matches('\0').is_empty() {
            continue;
        }
        let bars = bars(ap.int("Strength").unwrap_or(0));
        if let Some(known) = wifi.networks.iter_mut().find(|n| n.ssid == ssid) {
            known.bars = known.bars.max(bars);
            continue;
        }
        let failed = attempt.filter(|a| a.ssid == ssid).and_then(|a| a.failed);
        let link = match failed {
            _ if wifi.current.as_ref() == Some(&ssid) => if state == ACTIVATED { Link::Connected } else { Link::Connecting },
            Some(failure) => Link::Failed(failure),
            None => Link::Idle,
        };
        let saved = profiles.values().any(|p| p.ssid == ssid);
        wifi.networks.push(AccessPoint { security: security(ap), ssid, bars, saved, link });
    }
    wifi.networks.sort_by_key(|n| {
        let current = matches!(n.link, Link::Connected | Link::Connecting);
        (!current, !n.saved, std::cmp::Reverse(n.bars), n.ssid.to_lowercase())
    });
    Some(wifi)
}

pub fn show(objects: &Objects, profiles: &HashMap<String, Profile>, attempt: Option<&Attempt>) -> Network {
    let manager = objects.face(PATH, NAME);
    // Managed cards only: containers have virtual ones.
    let cards = objects.with(WIRED).map(|(path, wired)| (objects.face(path, DEVICE), wired));
    let wired = cards
        .filter(|(device, _)| device.flag("Managed") && device.int("State").is_some_and(|s| s != UNMANAGED))
        .map(|(device, wired)| {
            let state = device.int("State").unwrap_or(0);
            Wired {
                connected: state == ACTIVATED,
                cable: state > UNAVAILABLE,
                speed: wired.int("Speed").unwrap_or(0),
                address: if state == ACTIVATED { address(objects, device) } else { String::new() },
            }
        })
        .max_by_key(|w| (w.connected, w.cable));
    let portal = (manager.int("Connectivity") == Some(PORTAL)).then(|| {
        let uri = manager.text("ConnectivityCheckUri");
        if uri.starts_with("http") { uri } else { "http://neverssl.com/" }.to_string()
    });
    Network {
        primary: match manager.text("PrimaryConnectionType") {
            "" => Primary::None,
            "802-3-ethernet" => Primary::Wired,
            "802-11-wireless" => Primary::Wifi,
            _ => Primary::Other,
        },
        wired,
        wifi: wifi(objects, profiles, attempt),
        portal,
    }
}

/// Settings of a connection: what `AddAndActivateConnection` and `Update` take.
pub type Settings = HashMap<String, HashMap<String, Variant<'static>>>;

/// What NetworkManager needs to know of a new network beside what it finds out itself.
pub fn new_settings(security: Security, password: Option<&str>) -> Settings {
    let mut settings = Settings::new();
    if let (Security::Password { wpa3_only }, Some(password)) = (security, password) {
        settings.insert("802-11-wireless-security".into(), secured(wpa3_only, password));
    }
    settings
}

fn secured(wpa3_only: bool, password: &str) -> HashMap<String, Variant<'static>> {
    HashMap::from([
        ("key-mgmt".to_string(), Variant::from(if wpa3_only { "sae" } else { "wpa-psk" }.to_string())),
        ("psk".to_string(), Variant::from(password.to_string())),
    ])
}

/// Puts a new password into the settings of a saved network.
pub fn change_password(settings: &mut Settings, wpa3_only: bool, password: &str) {
    let section = settings.entry("802-11-wireless-security".into()).or_default();
    section.extend(secured(wpa3_only, password));
    // Kept by NetworkManager from now on, whoever had it before.
    section.remove("psk-flags");
    // Replaced by newer forms of the same, which NetworkManager would refuse to get twice.
    for section in ["ipv4", "ipv6"] {
        if let Some(ip) = settings.get_mut(section) {
            ip.remove("addresses");
            ip.remove("routes");
        }
    }
}

/// Whether NetworkManager would take it: 8 to 63 characters, or the key itself as 64 hexadecimal digits.
pub fn possible_password(password: &str) -> bool {
    match password.len() {
        8..=63 => true,
        64 => password.bytes().all(|b| b.is_ascii_hexdigit()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Val {
        Val::Text(s.into())
    }

    fn bytes(s: &str) -> Val {
        Val::List(s.bytes().map(|b| Val::Int(b.into())).collect())
    }

    fn computer(wifi_state: i64) -> Objects {
        let mut o = Objects::default();
        o.put(PATH, NAME, &[("PrimaryConnectionType", text("802-3-ethernet")), ("WirelessEnabled", Val::Bool(true)),
            ("WirelessHardwareEnabled", Val::Bool(true)), ("Connectivity", Val::Int(4))]);
        o.put("/eth", DEVICE, &[("State", Val::Int(100)), ("Managed", Val::Bool(true)), ("Ip4Config", text("/ip"))]);
        o.put("/eth", WIRED, &[("Speed", Val::Int(1000))]);
        o.put("/veth", DEVICE, &[("State", Val::Int(10)), ("Managed", Val::Bool(false))]);
        o.put("/veth", WIRED, &[("Speed", Val::Int(10000))]);
        o.put("/ip", IP4, &[("AddressData", Val::List(vec![Val::Dict([("address".to_string(), text("192.168.0.2"))].into())]))]);
        o.put("/wl", DEVICE, &[("State", Val::Int(wifi_state)), ("Managed", Val::Bool(true)), ("ActiveConnection", text("/ac"))]);
        o.put("/wl", WIRELESS, &[("AccessPoints", Val::List(["/1", "/2", "/3", "/4", "/5"].map(text).to_vec())), ("ActiveAccessPoint", text("/2"))]);
        let ap = |ssid: &str, strength, flags, rsn| [("Ssid", bytes(ssid)), ("Strength", Val::Int(strength)), ("Flags", Val::Int(flags)), ("RsnFlags", Val::Int(rsn))];
        o.put("/1", ACCESS_POINT, &ap("Cafe", 90, 0, 0));
        o.put("/2", ACCESS_POINT, &ap("Home", 40, 1, 0x100));
        o.put("/3", ACCESS_POINT, &ap("Home", 85, 1, 0x500));
        o.put("/4", ACCESS_POINT, &ap("Office", 60, 1, 0x200));
        o.put("/5", ACCESS_POINT, &ap("", 99, 1, 0x100));
        o
    }

    fn saved() -> HashMap<String, Profile> {
        HashMap::from([("/p".to_string(), Profile { ssid: "Home".into() })])
    }

    #[test]
    fn a_wired_computer_with_wifi_around() {
        let network = show(&computer(30), &saved(), None);
        assert_eq!(network.primary, Primary::Wired);
        assert_eq!(network.wired, Some(Wired { connected: true, cable: true, speed: 1000, address: "192.168.0.2".into() }));
        let wifi = network.wifi.unwrap();
        assert_eq!(wifi.current, None);
        let list: Vec<_> = wifi.networks.iter().map(|n| (n.ssid.as_str(), n.bars, n.security, n.saved, n.link)).collect();
        assert_eq!(list, [
            ("Home", 4, Security::Password { wpa3_only: false }, true, Link::Idle),
            ("Cafe", 4, Security::Open, false, Link::Idle),
            ("Office", 3, Security::Other, false, Link::Idle),
        ]);
    }

    #[test]
    fn connecting_connected_and_failed() {
        let link = |state, attempt: Option<&Attempt>| {
            let wifi = show(&computer(state), &saved(), attempt).wifi.unwrap();
            (wifi.current, wifi.networks[0].link)
        };
        assert_eq!(link(50, None), (Some("Home".into()), Link::Connecting));
        assert_eq!(link(100, None), (Some("Home".into()), Link::Connected));
        let attempt = Attempt { ssid: "Home".into(), new_profile: None, failed: Some(failure(7)) };
        assert_eq!(link(30, Some(&attempt)), (None, Link::Failed(Failure::Password)));
        assert_eq!(link(100, Some(&attempt)).1, Link::Connected);
    }

    #[test]
    fn switched_off_and_portals() {
        let mut o = computer(20);
        o.change(PATH, NAME, [("WirelessEnabled".to_string(), Val::Bool(false)), ("Connectivity".to_string(), Val::Int(2))].into());
        let network = show(&o, &saved(), None);
        assert_eq!(network.portal.as_deref(), Some("http://neverssl.com/"));
        let wifi = network.wifi.unwrap();
        assert!(!wifi.enabled && wifi.networks.is_empty());
    }

    #[test]
    fn the_strongest_access_point() {
        let o = computer(30);
        assert_eq!(best_access_point(&o, "/wl", "Home"), Some(("/3", Security::Password { wpa3_only: false })));
        assert_eq!(best_access_point(&o, "/wl", "Gone"), None);
        assert_eq!(wifi_device(&o), Some("/wl"));
    }

    #[test]
    fn passwords() {
        assert!(!possible_password("short") && possible_password("longenough") && !possible_password(&"x".repeat(64)));
        assert!(possible_password(&"a1".repeat(32)));
        assert!(new_settings(Security::Open, None).is_empty());
        let settings = new_settings(Security::Password { wpa3_only: true }, Some("longenough"));
        assert_eq!(settings["802-11-wireless-security"]["key-mgmt"], Variant::from("sae"));
        let mut settings = Settings::from([
            ("802-11-wireless-security".to_string(), HashMap::from([("psk-flags".to_string(), Variant::from(1u32))])),
            ("ipv4".to_string(), HashMap::from([("addresses".to_string(), Variant::from(0u32)), ("method".to_string(), Variant::from("auto"))])),
        ]);
        change_password(&mut settings, false, "longenough");
        assert_eq!(settings["802-11-wireless-security"].len(), 2);
        assert_eq!(settings["ipv4"].len(), 1);
    }
}
