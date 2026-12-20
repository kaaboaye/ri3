//! Finding, loading and applying the config.

use std::path::{Path, PathBuf};

use ri3_config::config::{Color, ColorClass as CfgColorClass, Config, Exec, LoadError};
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
    /// What is wrong with it, as text, and the first file something is wrong in.
    pub errors: Vec<String>,
    pub error_file: Option<String>,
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
    LoadedConfig { config: result.config, path: None, raw: AGENT_CONFIG.to_string(), files: Vec::new(), errors: Vec::new(), error_file: None }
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
    let errors = error_lines(&result.errors);
    for line in &errors {
        tracing::error!("{line}");
    }
    let error_file = result.errors.first().map(|error| match error {
        LoadError::Syntax { file, .. } => file.clone(),
        LoadError::Semantic(diagnostic) => diagnostic.file.clone(),
    });
    for w in &result.warnings {
        tracing::warn!("{w}");
    }
    let files = result
        .files
        .iter()
        .filter(|f| Some(*f) != path.as_ref())
        .map(|f| (f.clone(), std::fs::read_to_string(f).unwrap_or_default()))
        .collect();
    LoadedConfig { config: result.config, path, raw, files, errors, error_file }
}

/// Config errors as text: syntax errors with the place in the line marked, like i3 logs them.
fn error_lines(errors: &[LoadError]) -> Vec<String> {
    let mut lines = Vec::new();
    for error in errors {
        match error {
            LoadError::Syntax { error, .. } => lines.extend(error.report.iter().cloned()),
            LoadError::Semantic(diagnostic) => lines.push(diagnostic.to_string()),
        }
    }
    lines
}

/// `ri3 -C`: prints what is wrong with the config, and what in it only works on X11. Returns whether it is valid.
pub fn check(explicit: Option<&Path>) -> bool {
    let Some(path) = find_config(explicit) else {
        println!("no config file found; ri3 would use i3's default config");
        return true;
    };
    let result = Config::load(&path);
    println!("config: {}", path.display());
    for line in error_lines(&result.errors) {
        println!("{line}");
    }
    for warning in &result.warnings {
        println!("warning: {warning}");
    }
    result.errors.is_empty()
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
        background: color(c.background),
        focused: color_class(&c.focused),
        focused_tab_title: color_class(c.focused_tab_title.as_ref().unwrap_or(&c.focused_inactive)),
        focused_inactive: color_class(&c.focused_inactive),
        unfocused: color_class(&c.unfocused),
        urgent: color_class(&c.urgent),
    }
}

/// The commands of `exec` lines, without those that only start X11-only programs (the config loader says so).
fn started(execs: &[Exec]) -> impl Iterator<Item = String> {
    execs.iter().filter(|e| !e.only_x11()).map(|e| e.command.clone())
}

impl Ri3 {
    /// Applies a freshly loaded config to the running compositor.
    pub fn apply_config(&mut self, loaded: LoadedConfig) {
        let deco_height = self.text.deco_height(loaded.config.font.as_deref());
        self.tree.apply_settings(Settings::from_config(&loaded.config, deco_height));
        self.colors = colors(&loaded.config);
        self.needs_redraw = true;
        self.binding_mode = "default".into();
        self.config = loaded;
        self.primary_selection_shown.store(self.config.config.primary_selection, std::sync::atomic::Ordering::Relaxed);
    }

    /// Runs `exec` (first start only) and `exec_always` lines.
    pub fn run_startup_execs(&mut self, first_start: bool) {
        let mut commands: Vec<String> = Vec::new();
        if first_start {
            commands.extend(started(&self.config.config.exec));
        }
        commands.extend(started(&self.config.config.exec_always));
        for command in commands {
            self.spawn(&command);
        }
    }

    pub fn reload_config(&mut self) {
        let explicit = self.config_path_override.clone();
        let loaded = if self.agent_name.is_some() && explicit.is_none() { load_agent() } else { load(explicit.as_deref()) };
        self.apply_config(loaded);
        // Like i3, also when it was the active one: bars that show the mode start over.
        self.switch_mode("default".into());
        self.apply_input_config();
        // Like sway, a reload drops output changes made at runtime and applies the config again.
        self.output_management.changes.clear();
        self.configure_outputs();
        self.run_startup_execs(false);
        self.apply_layout();
        self.announce_shortcuts();
        self.broadcast_json(ri3_ipc::EventType::Workspace, br#"{"change":"reload"}"#);
        self.restart_bars();
        self.stop_nagbars();
        self.show_config_errors();
    }
}
