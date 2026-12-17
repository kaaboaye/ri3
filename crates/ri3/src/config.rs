//! Finding, loading and applying the config.

use std::path::{Path, PathBuf};

use ri3_config::config::{Color, ColorClass as CfgColorClass, Config, LoadError};
use ri3_tree::Settings;

use crate::render::{ColorClass, Colors};
use crate::state::Ri3;

/// Config of agent sessions: every app gets the whole screen (tabbed), which keeps screenshots readable.
pub const AGENT_CONFIG: &str = "font pango:DejaVu Sans 10\nworkspace_layout tabbed\n";

/// i3's stock config, used when no config file exists.
const DEFAULT_CONFIG: &str = include_str!("../../ri3-config/tests/fixtures/i3-etc-config");

/// The config as loaded, with what `GET_CONFIG` needs.
pub struct LoadedConfig {
    pub config: Config,
    pub path: Option<PathBuf>,
    pub raw: String,
    pub files: Vec<(PathBuf, String)>,
}

/// Where i3 looks for its config, with ri3's own location first.
pub fn find_config(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let config_dirs = std::env::var("XDG_CONFIG_DIRS").unwrap_or_else(|_| "/etc/xdg".into());
    let mut candidates = Vec::new();
    if let Some(ch) = &config_home {
        candidates.push(ch.join("ri3/config"));
        candidates.push(ch.join("i3/config"));
    }
    if let Some(h) = &home {
        candidates.push(h.join(".i3/config"));
    }
    for dir in config_dirs.split(':').filter(|d| !d.is_empty()) {
        candidates.push(Path::new(dir).join("i3/config"));
    }
    candidates.push("/etc/i3/config".into());
    candidates.into_iter().find(|p| p.is_file())
}

pub fn load_agent() -> LoadedConfig {
    let result = Config::from_str(AGENT_CONFIG, "<agent>");
    LoadedConfig { config: result.config, path: None, raw: AGENT_CONFIG.to_string(), files: Vec::new() }
}

pub fn load(explicit: Option<&Path>) -> LoadedConfig {
    let (result, path, raw) = match find_config(explicit) {
        Some(path) => {
            let raw = std::fs::read_to_string(&path).unwrap_or_default();
            (Config::load(&path), Some(path), raw)
        }
        None => {
            tracing::warn!("no config file found, using i3's default config");
            (Config::from_str(DEFAULT_CONFIG, "<default>"), None, DEFAULT_CONFIG.to_string())
        }
    };
    for err in &result.errors {
        match err {
            LoadError::Syntax { error, .. } => {
                for line in &error.report {
                    tracing::error!("{line}");
                }
            }
            LoadError::Semantic(d) => tracing::error!(file = %d.file, line = ?d.line, "{}", d.message),
        }
    }
    for w in &result.warnings {
        tracing::warn!(file = %w.file, line = ?w.line, "{}", w.message);
    }
    let files = result
        .files
        .iter()
        .filter(|f| Some(*f) != path.as_ref())
        .map(|f| (f.clone(), std::fs::read_to_string(f).unwrap_or_default()))
        .collect();
    LoadedConfig { config: result.config, path, raw, files }
}

fn color(c: Color) -> [f32; 4] {
    [c.red as f32 / 255.0, c.green as f32 / 255.0, c.blue as f32 / 255.0, c.alpha as f32 / 255.0]
}

fn color_class(c: &CfgColorClass) -> ColorClass {
    ColorClass {
        border: color(c.border),
        background: color(c.background),
        text: color(c.text),
        indicator: color(c.indicator),
        child_border: color(c.child_border),
    }
}

pub fn colors(config: &Config) -> Colors {
    let c = &config.colors;
    Colors {
        focused: color_class(&c.focused),
        focused_tab_title: color_class(c.focused_tab_title.as_ref().unwrap_or(&c.focused_inactive)),
        focused_inactive: color_class(&c.focused_inactive),
        unfocused: color_class(&c.unfocused),
        urgent: color_class(&c.urgent),
    }
}

impl Ri3 {
    /// Applies a freshly loaded config to the running compositor.
    pub fn apply_config(&mut self, loaded: LoadedConfig) {
        let deco_height = self.text.deco_height(loaded.config.font.as_deref());
        self.tree.settings = Settings::from_config(&loaded.config, deco_height);
        self.colors = colors(&loaded.config);
        self.binding_mode = "default".into();
        self.config = loaded;
    }

    /// Runs `exec` (first start only) and `exec_always` lines.
    pub fn run_startup_execs(&mut self, first_start: bool) {
        let mut commands: Vec<String> = Vec::new();
        if first_start {
            commands.extend(self.config.config.exec.iter().map(|e| e.command.clone()));
        }
        commands.extend(self.config.config.exec_always.iter().map(|e| e.command.clone()));
        for command in commands {
            self.spawn(&command);
        }
    }

    pub fn reload_config(&mut self) {
        let explicit = self.config_path_override.clone();
        let loaded = if self.agent_name.is_some() && explicit.is_none() { load_agent() } else { load(explicit.as_deref()) };
        self.apply_config(loaded);
        self.apply_input_config();
        // Like sway, a reload drops output changes made at runtime and applies the config again.
        self.output_management.changes.clear();
        self.configure_outputs();
        self.run_startup_execs(false);
        self.apply_layout();
        self.broadcast(ri3_ipc::EventType::Workspace, &serde_json::json!({ "change": "reload" }));
        self.restart_bars();
    }
}
