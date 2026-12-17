//! Menus as applications export them over D-Bus (`com.canonical.dbusmenu`): reading a `GetLayout` reply.

use ri3_icons::Image;
use zbus::{OwnedVariant, Variant};

use super::item::{Vardict, take};

/// The tick of a checkbox or radio entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    Off,
    On,
    /// Neither on nor off.
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    Check(Tick),
    Radio(Tick),
}

/// One line of a menu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// The application's number for it, 0 for the menu itself.
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub toggle: Option<Toggle>,
    pub icon: Option<Image>,
    /// Opens another menu, whose entries may only come once it is shown.
    pub submenu: bool,
    pub entries: Vec<Entry>,
}

/// The icon of an entry as the application sends it.
pub enum IconSource {
    Name(String),
    Png(Vec<u8>),
}

/// Deeper menus are cut off (a broken application could nest them without end).
const MAX_DEPTH: u32 = 16;

impl Entry {
    /// From a `(ia{sv}av)` node. Invisible entries are left out, and separators that separate nothing.
    pub fn parse(id: i32, mut p: Vardict, children: Vec<OwnedVariant>, icon: &mut dyn FnMut(IconSource) -> Option<Image>) -> Entry {
        Entry::build(id, &mut p, children.into_iter().map(Variant::from).collect(), icon, 0)
    }

    fn build(
        id: i32,
        p: &mut Vardict,
        children: Vec<Variant>,
        icon: &mut dyn FnMut(IconSource) -> Option<Image>,
        depth: u32,
    ) -> Entry {
        let tick = match take::<i32>(p, "toggle-state") {
            Some(0) => Tick::Off,
            Some(1) => Tick::On,
            _ => Tick::Mixed,
        };
        let toggle = match take::<String>(p, "toggle-type").as_deref() {
            Some("checkmark") => Some(Toggle::Check(tick)),
            Some("radio") => Some(Toggle::Radio(tick)),
            _ => None,
        };
        let name = take::<String>(p, "icon-name").filter(|n| !n.is_empty()).map(IconSource::Name);
        let png = take::<Vec<u8>>(p, "icon-data").filter(|d| !d.is_empty()).map(IconSource::Png);
        let mut entries: Vec<Entry> = Vec::new();
        if depth < MAX_DEPTH {
            for child in children {
                let Some((id, mut p, children)) = node(child) else { continue };
                if take::<bool>(&mut p, "visible") == Some(false) {
                    continue;
                }
                let entry = Entry::build(id, &mut p, children, icon, depth + 1);
                if !entry.separator || entries.last().is_some_and(|e| !e.separator) {
                    entries.push(entry);
                }
            }
            entries.pop_if(|e| e.separator);
        }
        Entry {
            id,
            label: label(&take::<String>(p, "label").unwrap_or_default()),
            enabled: take(p, "enabled").unwrap_or(true),
            separator: take::<String>(p, "type").as_deref() == Some("separator"),
            toggle,
            icon: name.and_then(&mut *icon).or_else(|| png.and_then(icon)),
            submenu: take::<String>(p, "children-display").as_deref() == Some("submenu") || !entries.is_empty(),
            entries,
        }
    }

    /// The entry (or the menu itself) with this id.
    pub fn find(&self, id: i32) -> Option<&Entry> {
        if self.id == id { Some(self) } else { self.entries.iter().find_map(|e| e.find(id)) }
    }

    /// Whether it does something when chosen.
    pub fn selectable(&self) -> bool {
        self.enabled && !self.separator
    }
}

/// The parts of a child node, a variant holding a `(ia{sv}av)`.
fn node(child: Variant) -> Option<(i32, Vardict, Vec<Variant>)> {
    let child = match child {
        Variant::Variant(inner) => *inner,
        other => other,
    };
    let Variant::Structure(fields) = child else { return None };
    let mut fields = fields.into_fields().into_iter();
    let (Some(Variant::I32(id)), Some(properties), Some(children)) = (fields.next(), fields.next(), fields.next()) else {
        return None;
    };
    let properties = Vardict::try_from(properties).ok()?;
    let Variant::Array(children) = children else { return None };
    Some((id, properties, Vec::<Variant>::try_from(children).ok()?))
}

/// A label without its mnemonic: `_Open` is `Open`, a doubled underscore is a real one.
fn label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '_' => out.extend(chars.next()),
            // Labels are one line.
            '\n' | '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    type Node = (i32, Vardict, Vec<OwnedVariant>);

    fn variant<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
        value.into().try_into_owned().unwrap()
    }

    fn entry<const N: usize>(id: i32, p: [(&str, OwnedVariant); N], children: Vec<Node>) -> Node {
        let p = p.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        (id, p, children.into_iter().map(variant).collect())
    }

    fn parse(root: Node) -> Entry {
        Entry::parse(root.0, root.1, root.2, &mut |source| match source {
            IconSource::Name(name) if name == "missing" => None,
            IconSource::Name(_) => Some(Image { size: 1, bgra: vec![1; 4] }),
            IconSource::Png(data) => Some(Image { size: 1, bgra: data }),
        })
    }

    #[test]
    fn labels_without_mnemonics() {
        assert_eq!(label("_Quit"), "Quit");
        assert_eq!(label("Save _As…"), "Save As…");
        assert_eq!(label("my__network"), "my_network");
        assert_eq!(label("trailing_"), "trailing");
    }

    #[test]
    fn reads_a_layout() {
        let separator = |id| entry(id, [("type", variant("separator"))], vec![]);
        let root = parse(entry(
            0,
            [("children-display", variant("submenu"))],
            vec![
                separator(1),
                entry(2, [("label", variant("_Wired")), ("enabled", variant(false))], vec![]),
                separator(3),
                entry(4, [("label", variant("hidden")), ("visible", variant(false))], vec![]),
                separator(5),
                entry(
                    6,
                    [
                        ("label", variant("On")),
                        ("toggle-type", variant("checkmark")),
                        ("toggle-state", variant(1)),
                        ("icon-name", variant("missing")),
                        ("icon-data", variant(vec![7u8; 4])),
                    ],
                    vec![],
                ),
                entry(7, [("label", variant("More"))], vec![entry(
                    8,
                    [("label", variant("Deep")), ("toggle-type", variant("radio")), ("toggle-state", variant(-1))],
                    vec![],
                )]),
                entry(9, [("label", variant("Later")), ("children-display", variant("submenu"))], vec![]),
                separator(10),
            ],
        ));
        let ids: Vec<i32> = root.entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, [2, 3, 6, 7, 9], "no separators at the ends or next to each other");
        assert!(!root.entries[0].selectable() && !root.entries[1].selectable());
        assert_eq!(root.entries[0].label, "Wired");
        assert_eq!(root.entries[2].toggle, Some(Toggle::Check(Tick::On)));
        assert_eq!(root.entries[2].icon.as_ref().unwrap().bgra, [7; 4]);
        assert!(root.entries[3].submenu && root.entries[4].submenu && !root.entries[2].submenu);
        assert_eq!(root.find(8).unwrap().toggle, Some(Toggle::Radio(Tick::Mixed)));
        assert_eq!(root.find(0).unwrap().entries.len(), 5);
        assert!(root.find(4).is_none());
    }

    #[test]
    fn ignores_malformed_children() {
        let mut root = entry(0, [], vec![entry(1, [("label", variant("ok"))], vec![])]);
        root.2.push(variant("not a node"));
        root.2.push(variant((1, 2)));
        assert_eq!(parse(root).entries.len(), 1);
    }
}
