//! What a D-Bus service with an object manager (NetworkManager, BlueZ) has, kept up to date from its signals.

use std::collections::{BTreeMap, HashMap};

use zbus::{OwnedVariant, Variant};

/// A property's value, as far as the controls need it.
#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Bool(bool),
    Int(i64),
    /// Also object paths.
    Text(String),
    /// Arrays and structs.
    List(Vec<Val>),
    Dict(Props),
    Other,
}

pub type Props = HashMap<String, Val>;
/// The interfaces of an object as a service sends them.
pub type Interfaces = HashMap<String, HashMap<String, OwnedVariant>>;

impl From<&Variant<'_>> for Val {
    fn from(value: &Variant<'_>) -> Val {
        match value {
            Variant::Bool(b) => Val::Bool(*b),
            Variant::U8(n) => Val::Int((*n).into()),
            Variant::I16(n) => Val::Int((*n).into()),
            Variant::U16(n) => Val::Int((*n).into()),
            Variant::I32(n) => Val::Int((*n).into()),
            Variant::U32(n) => Val::Int((*n).into()),
            Variant::I64(n) => Val::Int(*n),
            Variant::U64(n) => Val::Int(i64::try_from(*n).unwrap_or(i64::MAX)),
            Variant::Str(s) => Val::Text(s.to_string()),
            Variant::ObjectPath(p) => Val::Text(p.to_string()),
            Variant::Variant(v) => Val::from(&**v),
            Variant::Array(a) => Val::List(a.iter().map(Val::from).collect()),
            Variant::Structure(s) => Val::List(s.fields().iter().map(Val::from).collect()),
            Variant::Dict(d) => Val::Dict(
                d.iter()
                    .filter_map(|(k, v)| match Val::from(k) {
                        Val::Text(key) => Some((key, Val::from(v))),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => Val::Other,
        }
    }
}

pub fn props(map: &HashMap<String, OwnedVariant>) -> Props {
    map.iter().map(|(k, v)| (k.clone(), Val::from(&**v))).collect()
}

/// The properties of one interface of an object; empty if it does not have it.
#[derive(Debug, Clone, Copy)]
pub struct Face<'a>(Option<&'a Props>);

impl<'a> Face<'a> {
    pub fn of(props: &'a Props) -> Face<'a> {
        Face(Some(props))
    }

    pub fn exists(self) -> bool {
        self.0.is_some()
    }

    fn get(self, key: &str) -> Option<&'a Val> {
        self.0?.get(key)
    }

    pub fn text(self, key: &str) -> &'a str {
        match self.get(key) {
            Some(Val::Text(text)) => text,
            _ => "",
        }
    }

    pub fn flag(self, key: &str) -> bool {
        matches!(self.get(key), Some(Val::Bool(true)))
    }

    pub fn int(self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(Val::Int(n)) => Some(*n),
            _ => None,
        }
    }

    pub fn list(self, key: &str) -> &'a [Val] {
        match self.get(key) {
            Some(Val::List(list)) => list,
            _ => &[],
        }
    }

    /// A list of texts or object paths.
    pub fn texts(self, key: &str) -> impl Iterator<Item = &'a str> {
        self.list(key).iter().filter_map(|v| match v {
            Val::Text(text) => Some(text.as_str()),
            _ => None,
        })
    }

    /// Bytes as text (network names have no encoding; they are UTF-8 in practice).
    pub fn bytes(self, key: &str) -> Vec<u8> {
        let byte = |v: &Val| if let Val::Int(n) = v { u8::try_from(*n).ok() } else { None };
        self.list(key).iter().filter_map(byte).collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Objects(BTreeMap<String, HashMap<String, Props>>);

impl Objects {
    pub fn replace(&mut self, objects: impl IntoIterator<Item = (String, Interfaces)>) {
        self.0.clear();
        for (path, interfaces) in objects {
            self.add(path, &interfaces);
        }
    }

    pub fn add(&mut self, path: String, interfaces: &Interfaces) {
        let object = self.0.entry(path).or_default();
        object.extend(interfaces.iter().map(|(name, map)| (name.clone(), props(map))));
    }

    #[cfg(test)]
    pub fn put(&mut self, path: &str, interface: &str, list: &[(&str, Val)]) {
        let props = list.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        self.0.entry(path.to_string()).or_default().insert(interface.to_string(), props);
    }

    pub fn remove(&mut self, path: &str, interfaces: &[String]) {
        let Some(object) = self.0.get_mut(path) else { return };
        object.retain(|name, _| !interfaces.contains(name));
        if object.is_empty() {
            self.0.remove(path);
        }
    }

    /// New values of an interface's properties. Returns whether the object was known.
    pub fn change(&mut self, path: &str, interface: &str, changed: Props) -> bool {
        let Some(object) = self.0.get_mut(path) else { return false };
        object.entry(interface.to_string()).or_default().extend(changed);
        true
    }

    pub fn face(&self, path: &str, interface: &str) -> Face<'_> {
        Face(self.0.get(path).and_then(|object| object.get(interface)))
    }

    /// The objects with an interface.
    pub fn with<'a>(&'a self, interface: &'a str) -> impl Iterator<Item = (&'a str, Face<'a>)> {
        self.0.iter().filter_map(move |(path, object)| Some((path.as_str(), Face(Some(object.get(interface)?)))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_services_send() {
        let paths = Variant::from(vec![zbus::ObjectPath::try_from("/a").unwrap(), zbus::ObjectPath::try_from("/b").unwrap()]);
        let map = [("Ssid", Variant::from(b"caf\xc3\xa9".to_vec())), ("Paths", paths), ("Reason", Variant::from((120u32, 7u32))), ("On", Variant::from(true))];
        let map: HashMap<String, OwnedVariant> = map.into_iter().map(|(k, v)| (k.to_string(), v.try_into().unwrap())).collect();
        let mut objects = Objects::default();
        objects.add("/x".into(), &HashMap::from([("i".to_string(), map)]));
        let face = objects.face("/x", "i");
        assert_eq!(String::from_utf8_lossy(&face.bytes("Ssid")), "café");
        assert_eq!(face.texts("Paths").collect::<Vec<_>>(), ["/a", "/b"]);
        assert_eq!(face.list("Reason"), [Val::Int(120), Val::Int(7)]);
        assert!(face.flag("On") && !face.flag("Off"));
        assert!(objects.change("/x", "i", Props::from([("On".to_string(), Val::Bool(false))])));
        assert!(!objects.face("/x", "i").flag("On"));
        assert!(!objects.change("/y", "i", Props::new()));
        objects.remove("/x", &["i".to_string()]);
        assert_eq!(objects, Objects::default());
    }
}
