//! What the user agreed to: which app may have which shortcuts, and their keys. Kept in
//! `$XDG_STATE_HOME/ri3/shortcuts.json` until revoked.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::trigger::Trigger;

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Store {
    /// By app id.
    pub apps: BTreeMap<String, App>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct App {
    /// The user does not want to be asked about shortcuts of this app.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub never: bool,
    #[serde(default)]
    pub shortcuts: Vec<Allowed>,
}

/// A shortcut the user allowed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Allowed {
    pub id: String,
    #[serde(default)]
    pub description: String,
    /// As [`Trigger`] writes it. Without one the app has the shortcut, but no key presses it.
    #[serde(default)]
    pub trigger: Option<String>,
}

impl Allowed {
    pub fn trigger(&self) -> Option<Trigger> {
        Trigger::parse(self.trigger.as_deref()?).ok()
    }
}

impl App {
    pub fn get(&self, id: &str) -> Option<&Allowed> {
        self.shortcuts.iter().find(|s| s.id == id)
    }

    /// Adds a shortcut or changes the one with this id.
    pub fn set(&mut self, shortcut: Allowed) {
        match self.shortcuts.iter_mut().find(|s| s.id == shortcut.id) {
            Some(known) => *known = shortcut,
            None => self.shortcuts.push(shortcut),
        }
    }
}

impl Store {
    pub fn path() -> PathBuf {
        crate::agent::state_dir().join("shortcuts.json")
    }

    pub fn load(path: &Path) -> Store {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(path = %path.display(), %err, "cannot read the shortcuts of apps");
                }
                return Store::default();
            }
        };
        serde_json::from_str(&text).unwrap_or_else(|err| {
            let aside = path.with_extension("json.broken");
            tracing::warn!(%err, "cannot understand the shortcuts of apps, starting anew; the old file is {}", aside.display());
            let _ = std::fs::rename(path, aside);
            Store::default()
        })
    }

    /// Writes the file, or nothing of it if something goes wrong.
    pub fn save(&self, path: &Path) {
        let write = || {
            std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/")))?;
            let new = path.with_extension("json.new");
            let mut file =
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
            file.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
            file.write_all(b"\n")?;
            std::fs::rename(new, path)
        };
        if let Err(err) = write() {
            tracing::warn!(path = %path.display(), %err, "cannot save the shortcuts of apps");
        }
    }

    pub fn get(&self, app_id: &str, id: &str) -> Option<&Allowed> {
        self.apps.get(app_id)?.get(id)
    }

    /// The shortcut these keys belong to, other than the given one.
    pub fn holder(&self, trigger: &Trigger, app_id: &str, id: &str) -> Option<(&str, &Allowed)> {
        let all = self.apps.iter().flat_map(|(app, known)| known.shortcuts.iter().map(move |s| (app.as_str(), s)));
        all.filter(|(app, s)| (*app, s.id.as_str()) != (app_id, id)).find(|(_, s)| s.trigger().as_ref() == Some(trigger))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(id: &str, trigger: Option<&str>) -> Allowed {
        Allowed { id: id.into(), description: format!("{id}!"), trigger: trigger.map(str::to_string) }
    }

    #[test]
    fn survives_being_written_and_read() {
        let dir = std::env::temp_dir().join(format!("ri3-shortcuts-{}", std::process::id()));
        let path = dir.join("state/shortcuts.json");
        assert_eq!(Store::load(&path), Store::default(), "nothing there yet");
        let mut store = Store::default();
        let app = store.apps.entry("org.example.Dictation".into()).or_default();
        app.set(allowed("talk", Some("Scroll_Lock")));
        app.set(allowed("undo", None));
        app.set(allowed("undo", Some("F9")));
        store.apps.entry("org.example.Nosy".into()).or_default().never = true;
        store.save(&path);
        let loaded = Store::load(&path);
        assert_eq!(loaded, store);
        assert_eq!(loaded.apps["org.example.Dictation"].shortcuts.len(), 2);

        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Store::load(&path), Store::default());
        assert!(path.with_extension("json.broken").exists(), "kept for the user to look at");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_who_has_a_key() {
        let mut store = Store::default();
        store.apps.entry("a".into()).or_default().set(allowed("talk", Some("Scroll_Lock")));
        let key = Trigger::parse("Scroll_Lock").unwrap();
        assert_eq!(store.holder(&key, "b", "talk").map(|(app, s)| (app, s.id.as_str())), Some(("a", "talk")));
        assert_eq!(store.holder(&key, "a", "talk"), None, "its own");
        assert_eq!(store.holder(&Trigger::parse("Pause").unwrap(), "b", "talk"), None);
    }
}
