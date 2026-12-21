//! The parts of the config the tree needs, in the tree's own types.

use ri3_config::config::{self as cfg, Config};
use ri3_config::criteria::Criteria;

use crate::con::{BorderStyle, Gaps, Layout, Orientation};

/// Which outer borders to hide (i3's `hide_edge_borders`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HideEdgeBorders {
    #[default]
    None,
    Vertical,
    Horizontal,
    Both,
    /// Hide all borders when a workspace has a single visible window.
    Smart,
    /// Like `Smart`, but only when there are no outer gaps.
    SmartNoGaps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SmartGaps {
    #[default]
    Off,
    On,
    InverseOuter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusWrapping {
    Off,
    #[default]
    On,
    Force,
    Workspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PopupDuringFullscreen {
    Ignore,
    LeaveFullscreen,
    #[default]
    Smart,
    All,
}

/// `tiling_drag`: how tiling containers are dragged with the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TilingDrag {
    Off,
    /// With the `floating_modifier` held, anywhere on the window.
    #[default]
    Modifier,
    /// By the titlebar.
    Titlebar,
    ModifierOrTitlebar,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub default_border: BorderStyle,
    pub default_border_width: i32,
    pub default_floating_border: BorderStyle,
    pub default_floating_border_width: i32,
    pub hide_edge_borders: HideEdgeBorders,
    pub smart_gaps: SmartGaps,
    pub gaps: Gaps,
    /// `workspace <name> gaps …`, in config order.
    pub workspace_gaps: Vec<(String, cfg::WorkspaceGaps)>,
    /// `None` means "auto": by output aspect ratio.
    pub default_orientation: Orientation,
    /// `Default`, `Stacked` or `Tabbed`.
    pub workspace_layout: Layout,
    /// `workspace <name> output <outputs…>` assignments, in config order.
    pub workspace_outputs: Vec<(String, Vec<String>)>,
    /// Titlebar height in logical pixels (from the font, computed by the compositor).
    pub deco_height: i32,
    pub focus_wrapping: FocusWrapping,
    /// `mouse_warping output`: move the pointer along when focus moves to another output.
    pub mouse_warping: bool,
    pub focus_follows_mouse: bool,
    pub tiling_drag: TilingDrag,
    pub workspace_auto_back_and_forth: bool,
    /// -1 means unlimited.
    pub floating_minimum_size: (i32, i32),
    /// -1 means unlimited, 0 means the combined size of all outputs.
    pub floating_maximum_size: (i32, i32),
    pub popup_during_fullscreen: PopupDuringFullscreen,
    /// `for_window <criteria> <command>` rules, in config order.
    pub for_window: Vec<(Criteria, String)>,
    /// `assign <criteria> …` rules, in config order.
    pub assign: Vec<cfg::Assignment>,
    /// `no_focus <criteria>` rules.
    pub no_focus: Vec<Criteria>,
    /// Defined binding modes and their `pango_markup` flags (from `mode` blocks in config).
    pub modes: Vec<(String, bool)>,
}

/// What [`crate::tree::Tree::render`] reads of the [`Settings`]: a change of any of them lays the tree out again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LayoutSettingsKey {
    deco_height: i32,
    default_border_width: i32,
    default_floating_border_width: i32,
    hide_edge_borders: HideEdgeBorders,
    smart_gaps: SmartGaps,
    gaps: Gaps,
    popup_during_fullscreen: PopupDuringFullscreen,
}

impl Settings {
    pub(crate) fn layout_key(&self) -> LayoutSettingsKey {
        LayoutSettingsKey {
            deco_height: self.deco_height,
            default_border_width: self.default_border_width,
            default_floating_border_width: self.default_floating_border_width,
            hide_edge_borders: self.hide_edge_borders,
            smart_gaps: self.smart_gaps,
            gaps: self.gaps,
            popup_during_fullscreen: self.popup_during_fullscreen,
        }
    }
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            default_border: BorderStyle::Normal,
            default_border_width: 2,
            default_floating_border: BorderStyle::Normal,
            default_floating_border_width: 2,
            hide_edge_borders: HideEdgeBorders::None,
            smart_gaps: SmartGaps::Off,
            gaps: Gaps::default(),
            workspace_gaps: Vec::new(),
            default_orientation: Orientation::None,
            workspace_layout: Layout::Default,
            workspace_outputs: Vec::new(),
            deco_height: 18,
            focus_wrapping: FocusWrapping::On,
            mouse_warping: true,
            focus_follows_mouse: true,
            tiling_drag: TilingDrag::Modifier,
            workspace_auto_back_and_forth: false,
            floating_minimum_size: (75, 50),
            floating_maximum_size: (0, 0),
            popup_during_fullscreen: PopupDuringFullscreen::Smart,
            for_window: Vec::new(),
            assign: Vec::new(),
            no_focus: Vec::new(),
            modes: Vec::new(),
        }
    }
}

fn border_style(style: cfg::BorderStyle) -> BorderStyle {
    match style {
        cfg::BorderStyle::Normal => BorderStyle::Normal,
        cfg::BorderStyle::Pixel => BorderStyle::Pixel,
        cfg::BorderStyle::None => BorderStyle::None,
    }
}

impl Settings {
    /// The tree's view of a loaded config. `deco_height` comes from the font (see
    /// [`Settings::deco_height_for_font`]).
    pub fn from_config(config: &Config, deco_height: i32) -> Settings {
        let g = config.gaps;
        let workspace_gaps = config
            .workspaces
            .iter()
            .filter(|w| w.gaps != cfg::WorkspaceGaps::default())
            .map(|w| (w.name.clone(), w.gaps))
            .collect();
        Settings {
            default_border: border_style(config.default_border.style),
            default_border_width: config.default_border.width,
            default_floating_border: border_style(config.default_floating_border.style),
            default_floating_border_width: config.default_floating_border.width,
            hide_edge_borders: match config.hide_edge_borders {
                cfg::HideEdgeBorders::None => HideEdgeBorders::None,
                cfg::HideEdgeBorders::Vertical => HideEdgeBorders::Vertical,
                cfg::HideEdgeBorders::Horizontal => HideEdgeBorders::Horizontal,
                cfg::HideEdgeBorders::Both => HideEdgeBorders::Both,
                cfg::HideEdgeBorders::Smart => HideEdgeBorders::Smart,
                cfg::HideEdgeBorders::SmartNoGaps => HideEdgeBorders::SmartNoGaps,
            },
            smart_gaps: match config.smart_gaps {
                cfg::SmartGaps::Off => SmartGaps::Off,
                cfg::SmartGaps::On => SmartGaps::On,
                cfg::SmartGaps::InverseOuter => SmartGaps::InverseOuter,
            },
            gaps: Gaps { inner: g.inner, top: g.top, right: g.right, bottom: g.bottom, left: g.left },
            workspace_gaps,
            default_orientation: match config.default_orientation {
                cfg::DefaultOrientation::Horizontal => Orientation::Horizontal,
                cfg::DefaultOrientation::Vertical => Orientation::Vertical,
                cfg::DefaultOrientation::Auto => Orientation::None,
            },
            workspace_layout: match config.workspace_layout {
                cfg::WorkspaceLayout::Default => Layout::Default,
                cfg::WorkspaceLayout::Stacked => Layout::Stacked,
                cfg::WorkspaceLayout::Tabbed => Layout::Tabbed,
            },
            workspace_outputs: config
                .workspaces
                .iter()
                .filter(|w| !w.outputs.is_empty())
                .map(|w| (w.name.clone(), w.outputs.clone()))
                .collect(),
            deco_height,
            focus_wrapping: match config.focus_wrapping {
                cfg::FocusWrapping::Off => FocusWrapping::Off,
                cfg::FocusWrapping::On => FocusWrapping::On,
                cfg::FocusWrapping::Force => FocusWrapping::Force,
                cfg::FocusWrapping::Workspace => FocusWrapping::Workspace,
            },
            mouse_warping: config.mouse_warping == cfg::MouseWarping::Output,
            focus_follows_mouse: config.focus_follows_mouse,
            tiling_drag: match config.tiling_drag {
                cfg::TilingDrag::Off => TilingDrag::Off,
                cfg::TilingDrag::Modifier => TilingDrag::Modifier,
                cfg::TilingDrag::Titlebar => TilingDrag::Titlebar,
                cfg::TilingDrag::ModifierOrTitlebar => TilingDrag::ModifierOrTitlebar,
            },
            workspace_auto_back_and_forth: config.workspace_auto_back_and_forth,
            floating_minimum_size: (config.floating_minimum_size.width, config.floating_minimum_size.height),
            floating_maximum_size: (config.floating_maximum_size.width, config.floating_maximum_size.height),
            popup_during_fullscreen: match config.popup_during_fullscreen {
                cfg::PopupDuringFullscreen::Smart => PopupDuringFullscreen::Smart,
                cfg::PopupDuringFullscreen::LeaveFullscreen => PopupDuringFullscreen::LeaveFullscreen,
                cfg::PopupDuringFullscreen::Ignore => PopupDuringFullscreen::Ignore,
                cfg::PopupDuringFullscreen::All => PopupDuringFullscreen::All,
            },
            for_window: config.for_window.iter().map(|f| (f.criteria.clone(), f.command.clone())).collect(),
            assign: config.assign.clone(),
            no_focus: config.no_focus.clone(),
            modes: config.modes.iter().map(|m| (m.name.clone(), m.pango_markup)).collect(),
        }
    }
}

impl Settings {
    /// The configured gaps of a workspace as the tree keeps them: what they add to the global ones, so that both
    /// together are what the config says (i3's `gaps_for_workspace`). By its name, else by its number.
    pub fn gaps_for_workspace(&self, name: &str, num: i32) -> Gaps {
        let exact = self.workspace_gaps.iter().find(|(ws, _)| ws == name);
        let same_number = |ws: &str| num >= 0 && ws.bytes().all(|b| b.is_ascii_digit()) && ws.parse() == Ok(num);
        let Some((_, own)) = exact.or_else(|| self.workspace_gaps.iter().rfind(|(ws, _)| same_number(ws))) else {
            return Gaps::default();
        };
        let global = self.gaps;
        let added = |own: Option<i32>, global: i32| own.map_or(0, |own| own - global);
        Gaps {
            inner: added(own.inner, global.inner),
            top: added(own.top, global.top),
            right: added(own.right, global.right),
            bottom: added(own.bottom, global.bottom),
            left: added(own.left, global.left),
        }
    }

    /// Titlebar height for a font of the given pixel height, like i3's `render_deco_height`.
    pub fn deco_height_for_font(font_height: i32) -> i32 {
        font_height + 4 + (font_height & 1)
    }
}
