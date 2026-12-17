//! `.desktop` files: which icon belongs to an app id.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

struct Entry {
    icon: Option<String>,
    wm_class: Option<String>,
}

/// The desktop entries of all `applications` directories, read on first use and again when an unknown
/// application shows up (it may have just been installed).
pub struct DesktopEntries {
    dirs: Vec<PathBuf>,
    /// By desktop file id in lower case, without `.desktop`.
    entries: HashMap<String, Entry>,
    loaded: bool,
}

impl DesktopEntries {
    pub fn new(data_dirs: &[PathBuf]) -> DesktopEntries {
        let dirs = data_dirs.iter().map(|d| d.join("applications")).collect();
        DesktopEntries { dirs, entries: HashMap::new(), loaded: false }
    }

    pub fn icon_of(&mut self, app_id: &str) -> Option<String> {
        if !self.loaded {
            self.load();
            return self.find(app_id);
        }
        self.find(app_id).or_else(|| {
            self.load();
            self.find(app_id)
        })
    }

    /// The exact desktop file id first, then `StartupWMClass`, then ids that differ only in their reverse-DNS
    /// prefix (`org.mozilla.firefox` and `firefox`).
    fn find(&self, app_id: &str) -> Option<String> {
        let wanted = app_id.to_lowercase();
        let last = |id: &str| id.rsplit('.').next().unwrap_or(id).to_string();
        let entry = self
            .entries
            .get(&wanted)
            .or_else(|| self.entries.values().find(|e| e.wm_class.as_ref() == Some(&wanted)))
            .or_else(|| {
                let mut similar: Vec<_> =
                    self.entries.iter().filter(|(id, _)| **id == last(&wanted) || last(id) == wanted).collect();
                similar.sort_by_key(|(id, _)| id.len());
                similar.first().map(|(_, e)| *e)
            })?;
        entry.icon.clone()
    }

    fn load(&mut self) {
        self.loaded = true;
        self.entries.clear();
        for dir in self.dirs.clone() {
            self.load_dir(&dir, "");
        }
    }

    /// Files in subdirectories get the id `subdir-name`. Earlier directories win.
    fn load_dir(&mut self, dir: &Path, prefix: &str) {
        let Ok(files) = std::fs::read_dir(dir) else { return };
        for file in files.flatten() {
            let path = file.path();
            let name = file.file_name().to_string_lossy().to_lowercase();
            if path.is_dir() {
                if prefix.matches('-').count() < 4 {
                    self.load_dir(&path, &format!("{prefix}{name}-"));
                }
            } else if let Some(id) = name.strip_suffix(".desktop") {
                let id = format!("{prefix}{id}");
                if !self.entries.contains_key(&id)
                    && let Ok(text) = std::fs::read_to_string(&path)
                {
                    self.entries.insert(id, parse(&text));
                }
            }
        }
    }
}

fn parse(text: &str) -> Entry {
    let mut entry = Entry { icon: None, wm_class: None };
    let mut in_main_group = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_main_group = line == "[Desktop Entry]";
        } else if in_main_group && let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            match key.trim() {
                "Icon" if !value.is_empty() => entry.icon = Some(value.to_string()),
                "StartupWMClass" if !value.is_empty() => entry.wm_class = Some(value.to_lowercase()),
                _ => {}
            }
        }
    }
    entry
}
