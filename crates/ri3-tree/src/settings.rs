//! The parts of the config the tree needs, in the tree's own types.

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

#[derive(Debug, Clone)]
pub struct Settings {
    pub default_border: BorderStyle,
    pub default_border_width: i32,
    pub default_floating_border: BorderStyle,
    pub default_floating_border_width: i32,
    pub hide_edge_borders: HideEdgeBorders,
    pub smart_gaps: SmartGaps,
    pub gaps: Gaps,
    /// Per-workspace gaps by workspace name.
    pub workspace_gaps: Vec<(String, Gaps)>,
    /// `None` means "auto": by output aspect ratio.
    pub default_orientation: Orientation,
    /// `Default`, `Stacked` or `Tabbed`.
    pub workspace_layout: Layout,
    /// `workspace <name> output <outputs…>` assignments, in config order.
    pub workspace_outputs: Vec<(String, Vec<String>)>,
    /// Titlebar height in logical pixels (from the font, computed by the compositor).
    pub deco_height: i32,
    pub focus_wrapping: FocusWrapping,
    pub workspace_auto_back_and_forth: bool,
    /// -1 means unlimited.
    pub floating_minimum_size: (i32, i32),
    /// -1 means unlimited, 0 means the output size.
    pub floating_maximum_size: (i32, i32),
    pub popup_during_fullscreen: PopupDuringFullscreen,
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
            workspace_auto_back_and_forth: false,
            floating_minimum_size: (75, 50),
            floating_maximum_size: (0, 0),
            popup_during_fullscreen: PopupDuringFullscreen::Smart,
        }
    }
}

impl Settings {
    /// The first output a workspace is assigned to by name, or by number for numbered names.
    pub fn assigned_output(&self, name: &str, num: i32) -> Option<&str> {
        self.workspace_outputs
            .iter()
            .find(|(ws, _)| ws == name || (num >= 0 && crate::con::workspace_number(ws) == num && ws.parse::<i32>().is_ok()))
            .and_then(|(_, outputs)| outputs.first().map(String::as_str))
    }

    pub fn workspace_gaps(&self, name: &str) -> Option<Gaps> {
        self.workspace_gaps.iter().find(|(ws, _)| ws == name).map(|(_, g)| *g)
    }

    /// Titlebar height for a font of the given pixel height, like i3's `render_deco_height`.
    pub fn deco_height_for_font(font_height: i32) -> i32 {
        font_height + 4 + (font_height & 1)
    }
}
