//! What a tray item (`org.kde.StatusNotifierItem`) says about itself, and the picture that makes.

use std::collections::HashMap;
use std::path::PathBuf;

use ri3_icons::{Icons, Image};
use zbus::{ObjectPath, OwnedVariant, Variant};

/// D-Bus' `a{sv}`.
pub type Vardict = HashMap<String, OwnedVariant>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    /// Nothing to see: the item is hidden.
    Passive,
    #[default]
    Active,
    /// Shown with its attention icon.
    NeedsAttention,
}

/// An image as items send it: rows of ARGB pixels, alpha first, not premultiplied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixmap {
    pub width: i32,
    pub height: i32,
    pub argb: Vec<u8>,
}

/// An icon by name, with pixmaps in several sizes for items that draw their own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picture {
    pub name: String,
    pub pixmaps: Vec<Pixmap>,
}

/// How icons are drawn: their size in pixels, and the color of symbolic ones (`…-symbolic`, plain shapes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub size: u32,
    /// The size of icons in menus.
    pub menu_size: u32,
    pub color: [u8; 3],
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Properties {
    pub id: String,
    pub status: Status,
    pub icon: Picture,
    pub attention: Picture,
    pub overlay: Picture,
    /// Where the application keeps its own icons.
    pub theme_path: Option<PathBuf>,
    /// The object path of its `com.canonical.dbusmenu` menu, if it has one.
    pub menu: Option<String>,
    /// A left click opens the menu too.
    pub item_is_menu: bool,
}

/// Takes `key` out of `map`. Values of the wrong type count as missing.
pub fn take<T: TryFrom<OwnedVariant>>(map: &mut Vardict, key: &str) -> Option<T> {
    T::try_from(map.remove(key)?).ok()
}

impl Properties {
    pub fn parse(mut map: Vardict) -> Properties {
        let map = &mut map;
        let menu = map.remove("Menu").and_then(|v| match &*v {
            Variant::ObjectPath(path) => Some(path.to_string()),
            Variant::Str(path) => Some(path.to_string()),
            _ => None,
        });
        Properties {
            id: take(map, "Id").unwrap_or_default(),
            status: match take::<String>(map, "Status").as_deref() {
                Some("Passive") => Status::Passive,
                Some("NeedsAttention") => Status::NeedsAttention,
                _ => Status::Active,
            },
            icon: Picture::take(map, "Icon"),
            attention: Picture::take(map, "AttentionIcon"),
            overlay: Picture::take(map, "OverlayIcon"),
            theme_path: take::<String>(map, "IconThemePath").filter(|p| p.starts_with('/')).map(PathBuf::from),
            // Qt sends `/NO_DBUSMENU` for items without a menu, others an empty path.
            menu: menu.filter(|p| p != "/" && p != "/NO_DBUSMENU" && ObjectPath::try_from(p.as_str()).is_ok()),
            item_is_menu: take(map, "ItemIsMenu").unwrap_or(false),
        }
    }

    /// The item's picture now: the attention icon while it needs attention, with the overlay icon in the corner.
    pub fn image(&self, icons: &Icons, look: Look) -> Option<Image> {
        let icon = |picture: &Picture, look| picture.image(icons, look, self.theme_path.as_deref());
        let attention = (self.status == Status::NeedsAttention).then(|| icon(&self.attention, look)).flatten();
        let mut image = attention.or_else(|| icon(&self.icon, look)).or_else(|| {
            let missing = !(self.icon.name.is_empty() && self.icon.pixmaps.is_empty());
            missing.then(|| icons.named("image-missing", look.size)).flatten()
        })?;
        if let Some(emblem) = icon(&self.overlay, Look { size: look.size.div_ceil(2), ..look }) {
            image.put_in_corner(&emblem);
        }
        Some(image)
    }
}

impl Picture {
    /// From the `<prefix>Name` and `<prefix>Pixmap` properties.
    fn take(map: &mut Vardict, prefix: &str) -> Picture {
        let pixmaps: Vec<(i32, i32, Vec<u8>)> = take(map, &format!("{prefix}Pixmap")).unwrap_or_default();
        let complete = |p: &Pixmap| {
            p.width > 0 && p.height > 0 && p.argb.len() as u64 == p.width as u64 * p.height as u64 * 4
        };
        Picture {
            name: take(map, &format!("{prefix}Name")).unwrap_or_default(),
            pixmaps: pixmaps
                .into_iter()
                .map(|(width, height, argb)| Pixmap { width, height, argb })
                .filter(complete)
                .collect(),
        }
    }

    fn image(&self, icons: &Icons, look: Look, theme_path: Option<&std::path::Path>) -> Option<Image> {
        named_icon(icons, &self.name, look, theme_path).or_else(|| self.best_pixmap(look.size)?.image(look.size))
    }

    /// The smallest pixmap that does not have to be scaled up, else the largest.
    fn best_pixmap(&self, size: u32) -> Option<&Pixmap> {
        let side = |p: &&Pixmap| p.width.max(p.height) as u32;
        self.pixmaps.iter().filter(|p| side(p) >= size).min_by_key(side).or_else(|| self.pixmaps.iter().max_by_key(side))
    }
}

impl Pixmap {
    fn image(&self, size: u32) -> Option<Image> {
        let rgba: Vec<u8> = self.argb.as_chunks::<4>().0.iter().flat_map(|&[a, r, g, b]| [r, g, b, a]).collect();
        Image::from_rgba(self.width as u32, self.height as u32, &rgba, size)
    }
}

/// An icon from the theme (or a file by its path). Symbolic icons take the text color, and where the theme lacks
/// one its colored version does, as in GTK.
pub fn named_icon(icons: &Icons, name: &str, look: Look, theme_path: Option<&std::path::Path>) -> Option<Image> {
    if name.is_empty() {
        return None;
    }
    let find = |name: &str| icons.named_in(name, look.size, theme_path);
    let file = name.strip_suffix(".svg").or(name.strip_suffix(".png")).unwrap_or(name);
    match file.strip_suffix("-symbolic") {
        Some(colored) => match find(name) {
            Some(mut image) => {
                image.tint(look.color);
                Some(image)
            }
            None => find(colored),
        },
        None => find(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
        value.into().try_into_owned().unwrap()
    }

    fn dict<const N: usize>(entries: [(&str, OwnedVariant); N]) -> Vardict {
        entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    /// A pixmap of one color (ARGB).
    fn pixmap(size: i32, argb: [u8; 4]) -> (i32, i32, Vec<u8>) {
        (size, size, argb.repeat((size * size) as usize))
    }

    fn look(size: u32) -> Look {
        Look { size, menu_size: 1, color: [255, 255, 255] }
    }

    fn no_icons() -> Icons {
        Icons::with_dirs(&[], None)
    }

    /// The pixel at `(x, y)` as RGBA.
    fn pixel(image: &Image, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * image.size + x) * 4) as usize;
        [image.bgra[i + 2], image.bgra[i + 1], image.bgra[i], image.bgra[i + 3]]
    }

    #[test]
    fn parses_properties_and_tolerates_wrong_types() {
        let p = Properties::parse(dict([
            ("Id", variant("nm-applet")),
            ("Status", variant("NeedsAttention")),
            ("IconName", variant("nm-device-wired")),
            ("IconPixmap", variant(vec![pixmap(2, [255, 1, 2, 3]), (4, 4, vec![0; 3])])),
            ("OverlayIconName", variant(7u32)),
            ("IconThemePath", variant("/opt/app/icons")),
            ("Menu", variant(ObjectPath::try_from("/menu").unwrap())),
            ("ItemIsMenu", variant(true)),
        ]));
        assert_eq!((p.id.as_str(), p.status, p.item_is_menu), ("nm-applet", Status::NeedsAttention, true));
        assert_eq!(p.icon.name, "nm-device-wired");
        assert_eq!(p.icon.pixmaps.len(), 1, "a pixmap with missing pixels is dropped");
        assert_eq!(p.overlay, Picture::default());
        assert_eq!(p.theme_path.as_deref(), Some("/opt/app/icons".as_ref()));
        assert_eq!(p.menu.as_deref(), Some("/menu"));
    }

    #[test]
    fn items_without_a_menu() {
        // The last two as text: anything goes there.
        let path = |p| variant(ObjectPath::try_from(p).unwrap());
        for menu in [path("/"), path("/NO_DBUSMENU"), variant(""), variant("/not a path")] {
            assert_eq!(Properties::parse(dict([("Menu", menu)])).menu, None);
        }
        assert_eq!(Properties::parse(Vardict::new()), Properties::default());
        assert_eq!(Properties::parse(Vardict::new()).status, Status::Active);
        assert_eq!(Properties::parse(Vardict::new()).image(&no_icons(), look(16)), None);
    }

    #[test]
    fn picks_the_pixmap_that_fits() {
        let p = Properties::parse(dict([(
            "IconPixmap",
            variant(vec![pixmap(16, [255, 255, 0, 0]), pixmap(64, [255, 0, 255, 0]), pixmap(32, [255, 0, 0, 255])]),
        )]));
        let color = |size| pixel(&p.image(&no_icons(), look(size)).unwrap(), 5, 5);
        assert_eq!(color(16), [255, 0, 0, 255]);
        assert_eq!(color(17), [0, 0, 255, 255]);
        assert_eq!(color(100), [0, 255, 0, 255]);
    }

    #[test]
    fn attention_and_overlay() {
        let mut p = Properties::parse(dict([
            ("IconPixmap", variant(vec![pixmap(8, [255, 255, 0, 0])])),
            ("AttentionIconPixmap", variant(vec![pixmap(8, [255, 0, 255, 0])])),
            ("OverlayIconPixmap", variant(vec![pixmap(8, [255, 0, 0, 255])])),
        ]));
        let image = p.image(&no_icons(), look(8)).unwrap();
        assert_eq!((pixel(&image, 0, 0), pixel(&image, 7, 7)), ([255, 0, 0, 255], [0, 0, 255, 255]));
        p.status = Status::NeedsAttention;
        assert_eq!(pixel(&p.image(&no_icons(), look(8)).unwrap(), 0, 0), [0, 255, 0, 255]);
        p.attention = Picture::default();
        assert_eq!(pixel(&p.image(&no_icons(), look(8)).unwrap(), 0, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn symbolic_icons_take_the_text_color() {
        let dir = std::env::temp_dir().join(format!("ri3-bar-item-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#123456"/></svg>"##;
        std::fs::write(dir.join("a-symbolic.svg"), svg).unwrap();
        std::fs::write(dir.join("b.svg"), svg).unwrap();
        let look = Look { size: 8, menu_size: 1, color: [200, 100, 50] };
        let color = |name| named_icon(&no_icons(), name, look, Some(&dir)).map(|i| pixel(&i, 4, 4));
        assert_eq!(color("a-symbolic"), Some([200, 100, 50, 255]));
        assert_eq!(color("b-symbolic"), Some([0x12, 0x34, 0x56, 255]));
        assert_eq!(color("c-symbolic"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
