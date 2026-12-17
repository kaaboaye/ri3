//! Application icons for titlebars and the tray.
//!
//! Wayland windows only say which application they belong to (`app_id`). Its `.desktop` file names an icon, and
//! the icon theme has the image: [`Icons::for_app`] goes all the way. Everything here reads files, so call it
//! from a worker thread.

mod desktop;
mod image;
mod theme;

use std::path::{Path, PathBuf};

pub use image::Image;

use desktop::DesktopEntries;
use theme::Themes;

/// Looks up icons in the XDG data directories.
pub struct Icons {
    desktop: DesktopEntries,
    themes: Themes,
}

impl Icons {
    /// Uses `theme` (falling back to hicolor, like every icon lookup does) and the XDG base directories from the
    /// environment.
    pub fn new(theme: Option<&str>) -> Icons {
        Icons::with_dirs(&data_dirs(), theme)
    }

    /// Like [`Icons::new`] with explicit data directories, most important first.
    pub fn with_dirs(data_dirs: &[PathBuf], theme: Option<&str>) -> Icons {
        Icons { desktop: DesktopEntries::new(data_dirs), themes: Themes::new(data_dirs, theme) }
    }

    /// The icon of the application with this Wayland app id or X11 class, `size`×`size` pixels.
    pub fn for_app(&mut self, app_id: &str, size: u32) -> Option<Image> {
        match self.desktop.icon_of(app_id) {
            Some(icon) => self.named(&icon, size),
            // Many applications use their app id as the icon name.
            None => self.named(app_id, size).or_else(|| self.named(&app_id.to_lowercase(), size)),
        }
    }

    /// An icon by name (from the theme) or by absolute path, `size`×`size` pixels.
    pub fn named(&self, icon: &str, size: u32) -> Option<Image> {
        self.named_in(icon, size, None)
    }

    /// Like [`Icons::named`], looking also in `extra`, a directory with an application's own icons: plain files
    /// or laid out like the theme directories (a tray item's `IconThemePath`).
    pub fn named_in(&self, icon: &str, size: u32, extra: Option<&Path>) -> Option<Image> {
        let path = if Path::new(icon).is_absolute() { PathBuf::from(icon) } else { self.themes.find(icon, size, extra)? };
        Image::load(&path, size)
    }
}

/// `$XDG_DATA_HOME` and `$XDG_DATA_DIRS` with their defaults.
fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let system = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter().chain(std::env::split_paths(&system)).collect()
}

/// The icon theme GTK applications use (`gtk-icon-theme-name` in GTK's settings.ini), as a sensible default.
pub fn gtk_icon_theme() -> Option<String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    ["gtk-4.0", "gtk-3.0"].iter().find_map(|version| {
        let settings = std::fs::read_to_string(config.join(version).join("settings.ini")).ok()?;
        let value = settings.lines().find_map(|l| l.trim().strip_prefix("gtk-icon-theme-name")?.trim().strip_prefix('='))?;
        let value = value.trim().trim_matches('"');
        (!value.is_empty()).then(|| value.to_string())
    })
}
