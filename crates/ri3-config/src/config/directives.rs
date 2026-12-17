//! Applies the `cfg_*` calls of the parser to a [`Config`], like the functions in `i3/src/config_directives.c`,
//! and follows `include`s like `cfg_include` and `parse_file`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    AssignTarget, Assignment, BarConfig, Binding, Border, BorderStyle, Color, Config, DEFAULT_MODE, DefaultOrientation,
    Diagnostic, Exec, FocusOnWindowActivation, FocusWrapping, ForWindow, GapsKind, HideEdgeBorders, LoadError,
    LoadResult, Mode, Modifiers, MouseWarping, PopupDuringFullscreen, Problem, Size, SmartGaps, TilingDrag, TitleAlign,
    WorkspaceConfig, WorkspaceLayout, include, input, output,
};
use crate::criteria::Criteria;
use crate::output_name::kernel_name;
use crate::parser::{Call, ConfigEvent, parse_config_located};
use crate::preprocess::{Variables, preprocess};
use crate::util::{boolstr, clamp_i32, long_arg, str_arg, ws_name_to_number};

/// Loading state shared by the config file and everything it includes.
#[derive(Default)]
pub(super) struct Loader {
    config: Config,
    errors: Vec<LoadError>,
    warnings: Vec<Diagnostic>,
    files: Vec<PathBuf>,
    /// `set` variables; like in i3 they carry over into included files and back.
    variables: Variables,
    /// The criteria of the directive being parsed (`cfg_criteria_add`).
    criteria: Criteria,
    /// The `mode` block being parsed: its name and whether it is Pango markup. `None` outside of mode blocks
    /// and inside blocks with an invalid name.
    mode: Option<(String, bool)>,
    /// The `bar` block being parsed.
    bar: Option<BarConfig>,
    /// Index into `config.workspaces` of the `workspace <name> output …` line being parsed, which calls
    /// `cfg_workspace` once per output.
    workspace: Option<usize>,
    /// Index into `config.outputs` of the `output <name> …` line being parsed.
    output: Option<usize>,
    /// Index into `config.inputs` of the `input <identifier> …` line or block being parsed.
    input: Option<usize>,
}

impl Loader {
    /// Reads and loads a file, given as a canonical path.
    pub(super) fn load_file(&mut self, path: &Path) -> io::Result<()> {
        let bytes = std::fs::read(path)?;
        self.files.push(path.to_path_buf());
        let dir = path.parent().unwrap_or(Path::new("/"));
        self.load_text(&String::from_utf8_lossy(&bytes), &path.display().to_string(), dir);
        Ok(())
    }

    /// Loads config text named `file`, resolving relative includes against `dir`.
    pub(super) fn load_text(&mut self, raw: &str, file: &str, dir: &Path) {
        let preprocessed = preprocess(raw, &mut self.variables);
        if preprocessed.invalid_sets {
            let message = "malformed `set` line: variable names must start with $".to_string();
            self.error(LoadError::Semantic(Diagnostic { file: file.to_string(), line: None, message }));
        }
        for (line, event) in parse_config_located(&preprocessed.text, file) {
            match event {
                ConfigEvent::Error(error) => self.error(LoadError::Syntax { file: file.to_string(), error }),
                ConfigEvent::Call(call) => {
                    let mut problems = Vec::new();
                    self.apply(&call, dir, &mut problems);
                    for problem in problems {
                        let at = |message| Diagnostic { file: file.to_string(), line: Some(line), message };
                        match problem {
                            Problem::Error(message) => self.error(LoadError::Semantic(at(message))),
                            Problem::Warning(message) => self.warnings.push(at(message)),
                        }
                    }
                }
            }
        }
    }

    pub(super) fn error(&mut self, error: LoadError) {
        self.errors.push(error);
    }

    /// Finishes loading like `load_configuration`: bars without a font get the global one.
    pub(super) fn finish(mut self) -> LoadResult {
        if let Some(font) = &self.config.font {
            for bar in &mut self.config.bars {
                bar.font.get_or_insert_with(|| font.clone());
            }
        }
        LoadResult { config: self.config, errors: self.errors, warnings: self.warnings, files: self.files }
    }

    fn apply(&mut self, call: &Call, dir: &Path, problems: &mut Vec<Problem>) {
        let text = |i: usize| str_arg(call, i).unwrap_or_default().to_string();
        let flag = |i: usize| boolstr(str_arg(call, i).unwrap_or_default());
        let config = &mut self.config;
        match call.func {
            "cfg_criteria_init" => self.criteria = Criteria::default(),
            "cfg_criteria_add" => self.criteria.add(&text(0), str_arg(call, 1)),
            "cfg_criteria_pop_state" => {}
            "cfg_include" => self.include(&text(0), dir, problems),
            "cfg_font" => config.font = Some(text(0)),
            "cfg_binding" | "cfg_mode_binding" => self.binding(call, problems),
            "cfg_enter_mode" => {
                let name = text(1);
                if name == DEFAULT_MODE {
                    problems.push(Problem::Error(format!(
                        "you cannot use the name \"{DEFAULT_MODE}\" for your mode, its bindings are ignored"
                    )));
                    self.mode = None;
                } else {
                    if config.mode(&name).is_some() {
                        problems.push(Problem::Warning(format!(
                            "the binding mode \"{name}\" is defined at least twice, its bindings are merged"
                        )));
                    }
                    self.mode = Some((name, str_arg(call, 0).is_some()));
                }
            }
            "cfg_exec" => {
                let exec = Exec { command: text(2), no_startup_id: str_arg(call, 1).is_some() };
                if str_arg(call, 0) == Some("exec") { config.exec.push(exec) } else { config.exec_always.push(exec) }
            }
            "cfg_for_window" => {
                if let Some(criteria) = self.checked_criteria("for_window", false, problems) {
                    self.config.for_window.push(ForWindow { criteria, command: text(0) });
                }
            }
            "cfg_assign" | "cfg_assign_output" => {
                let Some(criteria) = self.checked_criteria("assign", true, problems) else { return };
                let target = if call.func == "cfg_assign_output" {
                    AssignTarget::Output(kernel_name(&text(0)))
                } else if long_arg(call, 1) != 0 {
                    let name = text(0);
                    let Some(number) = ws_name_to_number(&name) else {
                        problems.push(Problem::Error(format!(
                            "assign: could not parse initial part of \"{name}\" as a number, ignoring it"
                        )));
                        return;
                    };
                    AssignTarget::WorkspaceNumber { number, name }
                } else {
                    AssignTarget::Workspace(text(0))
                };
                self.config.assign.push(Assignment { criteria, target });
            }
            "cfg_no_focus" => {
                if let Some(criteria) = self.checked_criteria("no_focus", false, problems) {
                    self.config.no_focus.push(criteria);
                }
            }
            "cfg_gaps" => {
                let Some(kind) = GapsKind::parse(&text(1)) else {
                    problems.push(Problem::Error(format!("invalid gaps scope \"{}\"", text(1))));
                    return;
                };
                let pixels = clamp_i32(long_arg(call, 2));
                match str_arg(call, 0) {
                    None => config.gaps.set(kind, pixels),
                    Some(workspace) => {
                        let index = self.workspace_index(workspace);
                        self.config.workspaces[index].gaps.set(kind, pixels);
                    }
                }
            }
            "cfg_workspace" => self.workspace_output(str_arg(call, 0), kernel_name(&text(1)), problems),
            "cfg_smart_borders" => {
                if str_arg(call, 0) == Some("no_gaps") {
                    config.hide_edge_borders = HideEdgeBorders::SmartNoGaps;
                } else if flag(0) {
                    if config.hide_edge_borders == HideEdgeBorders::None {
                        config.hide_edge_borders = HideEdgeBorders::Smart;
                    } else {
                        problems.push(Problem::Warning(
                            "both hide_edge_borders and smart_borders are used, ignoring the deprecated \
                             smart_borders"
                                .into(),
                        ));
                    }
                }
            }
            "cfg_smart_gaps" => {
                config.smart_gaps = match str_arg(call, 0) {
                    Some("inverse_outer") => SmartGaps::InverseOuter,
                    _ if flag(0) => SmartGaps::On,
                    _ => SmartGaps::Off,
                }
            }
            "cfg_floating_minimum_size" | "cfg_floating_maximum_size" => {
                let size = Size { width: clamp_i32(long_arg(call, 0)), height: clamp_i32(long_arg(call, 1)) };
                if call.func == "cfg_floating_minimum_size" {
                    config.floating_minimum_size = size;
                } else {
                    config.floating_maximum_size = size;
                }
            }
            "cfg_floating_modifier" => config.floating_modifier = Modifiers::from_names(&text(0)),
            "cfg_tiling_drag_swap_modifier" => config.tiling_drag_swap_modifier = Modifiers::from_names(&text(0)),
            "cfg_default_orientation" => {
                config.default_orientation = match str_arg(call, 0) {
                    Some("horizontal") => DefaultOrientation::Horizontal,
                    Some("vertical") => DefaultOrientation::Vertical,
                    _ => DefaultOrientation::Auto,
                }
            }
            "cfg_workspace_layout" => {
                config.workspace_layout = match str_arg(call, 0) {
                    Some("default") => WorkspaceLayout::Default,
                    Some("stacking" | "stacked") => WorkspaceLayout::Stacked,
                    _ => WorkspaceLayout::Tabbed,
                }
            }
            "cfg_default_border" => {
                let width = clamp_i32(long_arg(call, 2));
                let border = match str_arg(call, 1) {
                    Some("1pixel") => Border { style: BorderStyle::Pixel, width: 1 },
                    Some("none") => Border { style: BorderStyle::None, width: 0 },
                    Some("pixel") => Border { style: BorderStyle::Pixel, width },
                    _ => Border { style: BorderStyle::Normal, width },
                };
                match str_arg(call, 0) {
                    Some("default_border" | "new_window") => config.default_border = border,
                    _ => config.default_floating_border = border,
                }
            }
            "cfg_hide_edge_borders" => {
                config.hide_edge_borders = match str_arg(call, 0) {
                    Some("smart_no_gaps") => HideEdgeBorders::SmartNoGaps,
                    Some("smart") => HideEdgeBorders::Smart,
                    Some("vertical") => HideEdgeBorders::Vertical,
                    Some("horizontal") => HideEdgeBorders::Horizontal,
                    Some("both") => HideEdgeBorders::Both,
                    Some("none") => HideEdgeBorders::None,
                    _ if flag(0) => HideEdgeBorders::Vertical,
                    _ => HideEdgeBorders::None,
                }
            }
            "cfg_focus_follows_mouse" => config.focus_follows_mouse = flag(0),
            "cfg_mouse_warping" => match str_arg(call, 0) {
                Some("none") => config.mouse_warping = MouseWarping::None,
                Some("output") => config.mouse_warping = MouseWarping::Output,
                _ => {}
            },
            "cfg_focus_wrapping" => {
                config.focus_wrapping = match str_arg(call, 0) {
                    Some("force") => FocusWrapping::Force,
                    Some("workspace") => FocusWrapping::Workspace,
                    _ if flag(0) => FocusWrapping::On,
                    _ => FocusWrapping::Off,
                }
            }
            "cfg_force_focus_wrapping" => {
                if flag(0) {
                    config.focus_wrapping = FocusWrapping::Force;
                } else if config.focus_wrapping == FocusWrapping::Force {
                    config.focus_wrapping = FocusWrapping::On;
                }
            }
            "cfg_workspace_back_and_forth" => config.workspace_auto_back_and_forth = flag(0),
            "cfg_force_display_urgency_hint" => {
                config.force_display_urgency_hint = Duration::from_millis(long_arg(call, 0).max(0) as u64);
            }
            "cfg_focus_on_window_activation" => {
                config.focus_on_window_activation = match str_arg(call, 0) {
                    Some("smart") => FocusOnWindowActivation::Smart,
                    Some("urgent") => FocusOnWindowActivation::Urgent,
                    Some("focus") => FocusOnWindowActivation::Focus,
                    Some("none") => FocusOnWindowActivation::None,
                    _ => {
                        problems.push(Problem::Error(format!(
                            "unknown focus_on_window_activation mode \"{}\", ignoring it",
                            text(0)
                        )));
                        return;
                    }
                }
            }
            "cfg_title_align" => {
                config.title_align = match str_arg(call, 0) {
                    Some("center") => TitleAlign::Center,
                    Some("right") => TitleAlign::Right,
                    _ => TitleAlign::Left,
                }
            }
            "cfg_show_marks" => config.show_marks = flag(0),
            "cfg_ipc_socket" => config.ipc_socket = Some(text(0)),
            "cfg_ipc_kill_timeout" => {
                config.ipc_kill_timeout = Duration::from_millis(long_arg(call, 0).max(0) as u64);
            }
            "cfg_popup_during_fullscreen" => {
                config.popup_during_fullscreen = match str_arg(call, 0) {
                    Some("ignore") => PopupDuringFullscreen::Ignore,
                    Some("leave_fullscreen") => PopupDuringFullscreen::LeaveFullscreen,
                    Some("all") => PopupDuringFullscreen::All,
                    _ => PopupDuringFullscreen::Smart,
                }
            }
            "cfg_tiling_drag" => {
                config.tiling_drag = match str_arg(call, 0) {
                    Some("modifier") => TilingDrag::Modifier,
                    Some("titlebar") => TilingDrag::Titlebar,
                    Some("modifier,titlebar" | "titlebar,modifier") => TilingDrag::ModifierOrTitlebar,
                    _ => TilingDrag::Off,
                }
            }
            "cfg_color_single" => config.colors.background = Color::from_config(&text(1), problems),
            "cfg_color" => {
                let values = [1, 2, 3, 4, 5].map(|i| str_arg(call, i));
                config.colors.set(&text(0), values, problems);
            }
            "cfg_force_xinerama" | "cfg_disable_randr15" | "cfg_fake_outputs" | "cfg_restart_state" => {
                let directive = call.func.trim_start_matches("cfg_");
                problems.push(Problem::Warning(format!("{directive} only applies to X11, ignoring it")));
            }
            "cfg_bar_start" => self.bar = Some(BarConfig::default()),
            "cfg_bar_finish" => {
                if let Some(mut bar) = self.bar.take() {
                    if bar.id.is_empty() {
                        bar.id = format!("bar-{}", config.bars.len());
                    }
                    config.bars.push(bar);
                }
            }
            output_directive if output_directive.starts_with("cfg_output") => {
                output::apply(config, &mut self.output, call, problems);
            }
            input_directive if input_directive.starts_with("cfg_input") => {
                input::apply(config, &mut self.input, call, problems);
            }
            bar_directive if bar_directive.starts_with("cfg_bar_") => {
                if let Some(bar) = &mut self.bar {
                    bar.apply(call, problems);
                }
            }
            other => problems.push(Problem::Warning(format!("unsupported directive {other}, ignoring it"))),
        }
    }

    /// `cfg_include`: loads every file the pattern names, each file at most once.
    fn include(&mut self, pattern: &str, dir: &Path, problems: &mut Vec<Problem>) {
        let paths = match include::expand(pattern, dir) {
            Ok(paths) => paths,
            Err(message) => {
                problems.push(Problem::Error(format!("include {pattern}: {message}")));
                return;
            }
        };
        for path in paths {
            match std::fs::canonicalize(&path) {
                Err(error) => {
                    problems.push(Problem::Warning(format!("include: skipping {}: {error}", path.display())));
                }
                Ok(real) if self.files.contains(&real) => {}
                Ok(real) => {
                    if let Err(error) = self.load_file(&real) {
                        problems.push(Problem::Error(format!("include: cannot read {}: {error}", real.display())));
                    }
                }
            }
        }
    }

    /// `cfg_binding` / `cfg_mode_binding`: adds a binding to the default mode or the current mode block.
    fn binding(&mut self, call: &Call, problems: &mut Vec<Problem>) {
        let (name, pango_markup) = match (&self.mode, call.func) {
            (_, "cfg_binding") => (DEFAULT_MODE, false),
            (Some((name, pango_markup)), _) => (name.as_str(), *pango_markup),
            // Inside a mode block with an invalid name, which was already reported.
            (None, _) => return,
        };
        let args = [0, 1, 2, 3, 4, 5, 6, 7].map(|i| str_arg(call, i));
        let Some(binding) = Binding::from_config(args, problems) else { return };
        let modes = &mut self.config.modes;
        let index = modes.iter().position(|mode| mode.name == name).unwrap_or_else(|| {
            modes.push(Mode { name: name.to_string(), pango_markup, bindings: Vec::new() });
            modes.len() - 1
        });
        modes[index].add(binding, problems);
    }

    /// The criteria of the current `for_window`/`assign`/`no_focus`, unless i3 would ignore the directive.
    fn checked_criteria(&self, directive: &str, is_assign: bool, problems: &mut Vec<Problem>) -> Option<Criteria> {
        let message = if let Some(error) = &self.criteria.error {
            format!("{directive}: invalid criteria ({error}), ignoring it")
        } else if self.criteria.is_empty() {
            format!("{directive}: empty criteria, ignoring it")
        } else if is_assign && self.criteria.window_mode.is_some() {
            format!("{directive}: criteria with tiling/floating are not supported, ignoring it")
        } else {
            return Some(self.criteria.clone());
        };
        problems.push(Problem::Error(message));
        None
    }

    /// `cfg_workspace`: `workspace <name> output <output>`, called again with no name for further outputs.
    fn workspace_output(&mut self, name: Option<&str>, output: String, problems: &mut Vec<Problem>) {
        if let Some(name) = name {
            let assigned =
                self.config.workspaces.iter().any(|ws| ws.name.eq_ignore_ascii_case(name) && !ws.outputs.is_empty());
            if assigned {
                problems.push(Problem::Error(format!("duplicate output assignment for workspace \"{name}\"")));
                self.workspace = None;
                return;
            }
            self.workspace = Some(self.workspace_index(name));
        }
        if let Some(index) = self.workspace {
            self.config.workspaces[index].outputs.push(output);
        }
    }

    /// The `config.workspaces` entry for `name` (compared case-insensitively), created if needed.
    fn workspace_index(&mut self, name: &str) -> usize {
        let workspaces = &mut self.config.workspaces;
        workspaces.iter().position(|ws| ws.name.eq_ignore_ascii_case(name)).unwrap_or_else(|| {
            workspaces.push(WorkspaceConfig { name: name.to_string(), ..WorkspaceConfig::default() });
            workspaces.len() - 1
        })
    }
}
