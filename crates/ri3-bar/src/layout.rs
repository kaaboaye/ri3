//! Where everything goes on the bar, computed like i3bar's `draw_bars` (`i3bar/src/xcb.c`), without drawing:
//! workspace buttons and the binding mode indicator from the left, the tray at the right end, the status line
//! right-aligned next to it, blocks switched to their `short_text` (then clipped on the left) when it does not
//! fit. Also the reverse: what a click at some x hits.

use crate::protocol::{Align, Block, MinWidth};

/// Horizontal space between a button's label and its border.
pub const WS_HOFF: i32 = 4;
/// Vertical space between a button's label and its border.
pub const WS_VOFF: i32 = 3;
/// Space between two buttons.
pub const WS_SPACING: i32 = 1;
/// Space between the status line and the buttons, and between it and the tray.
pub const SB_HOFF: i32 = 4;
/// More space between the status line and the tray.
pub const TRAY_LOFF: i32 = 2;
/// Vertical space between the bar's edge and a separator line.
pub const SEP_VOFF: i32 = 4;

/// Measures text in the bar's font.
pub trait Measure {
    fn text_width(&self, text: &str, markup: bool) -> i32;
}

/// The bar's height: the font plus button borders, then `padding` top and bottom, or `height` if set alone.
pub fn bar_height(font_height: i32, height: u32, padding_top: i32, padding_bottom: i32, padding_set: bool) -> i32 {
    let default = font_height + 2 * WS_VOFF;
    if height > 0 && !padding_set {
        return height as i32;
    }
    default + padding_top + padding_bottom
}

/// The size of tray icons: what `tray_padding` leaves of the bar's height.
pub fn tray_icon_size(bar_height: i32, tray_padding: i32) -> i32 {
    (bar_height - 2 * tray_padding).max(1)
}

/// A workspace button or the binding mode indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Button {
    pub x: i32,
    pub width: i32,
    pub text_width: i32,
}

/// Width of a button around a label `text_width` wide.
pub fn button_width(text_width: i32, min_width: i32) -> i32 {
    (text_width + 2 * WS_HOFF + 2).max(min_width)
}

/// One status block on the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockLayout {
    /// Index into the status line's blocks.
    pub index: usize,
    /// Showing the `short_text`.
    pub short: bool,
    /// Left edge, relative to the start of the (unclipped) status line.
    pub x: i32,
    /// Text width plus the borders.
    pub width: i32,
    /// Space before the text for `min_width` with `align`.
    pub x_offset: i32,
    /// `width` plus the `min_width` padding on both sides.
    pub full_width: i32,
    /// Where the separator line after this block goes (relative like `x`), if drawn.
    pub separator_x: Option<i32>,
    /// The end of the separator block after this block.
    pub separator_end: i32,
}

/// The status line on the bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLayout {
    pub blocks: Vec<BlockLayout>,
    /// Total width of the status line.
    pub width: i32,
    /// Where its visible part starts on the bar.
    pub x: i32,
    pub visible_width: i32,
    /// How much is cut off on the left when it does not fit.
    pub clip_left: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BarLayout {
    pub workspaces: Vec<Button>,
    pub mode: Option<Button>,
    pub status: Option<StatusLayout>,
    pub tray: Option<TrayLayout>,
    /// ri3's controls at the right end.
    pub controls: Vec<ControlLayout>,
}

/// One symbol of ri3's controls: its stretch of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlLayout {
    pub x: i32,
    pub width: i32,
}

/// The tray, if it has icons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayLayout {
    /// Left edges of the icons.
    pub icons: Vec<i32>,
    /// Their width and height, and their distance from the bar's top, its right end and each other.
    pub size: i32,
    pub padding: i32,
}

/// What the layout needs to know.
pub struct Input<'a> {
    pub bar_width: i32,
    pub padding_left: i32,
    pub padding_right: i32,
    /// Label widths of the workspace buttons.
    pub workspaces: &'a [i32],
    /// Label width of the binding mode indicator, if shown.
    pub mode: Option<i32>,
    /// `workspace_min_width`.
    pub min_width: i32,
    pub blocks: &'a [Block],
    /// Width of the `separator_symbol`, if one is set.
    pub separator_symbol: Option<i32>,
    /// How many icons the tray on this bar has.
    pub tray_icons: usize,
    pub tray_icon_size: i32,
    pub tray_padding: i32,
    /// Widths of the symbols of ri3's controls.
    pub controls: &'a [i32],
}

/// What a click hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Workspace(usize),
    Mode,
    /// A status block, with the click's x relative to the block and the block's width.
    Block { index: usize, relative_x: i32, width: i32 },
    /// The status line, but between blocks.
    Status,
    Tray(usize),
    /// One of ri3's controls.
    Control(usize),
    Nothing,
}

/// The default `separator_block_width`.
fn separator_block_width(block: &Block, symbol: Option<i32>) -> i32 {
    match block.separator_block_width {
        Some(w) => w as i32,
        None => symbol.map_or(9, |w| 8 + w),
    }
}

/// i3bar's `predict_block_length`: (width, x_offset, full_width); 0 wide for empty text.
fn block_size(block: &Block, short: bool, measure: &dyn Measure) -> (i32, i32, i32) {
    let text = match (&block.short_text, short) {
        (Some(s), true) => s,
        _ => &block.full_text,
    };
    if text.is_empty() {
        return (0, 0, 0);
    }
    let mut width = measure.text_width(text, block.markup);
    if block.border.is_some() {
        width += (block.border_left + block.border_right) as i32;
    }
    let min_width = match &block.min_width {
        Some(MinWidth::Pixels(px)) => *px as i32,
        Some(MinWidth::Text(t)) => measure.text_width(t, block.markup),
        None => 0,
    };
    let (x_offset, x_append) = if min_width <= width {
        (0, 0)
    } else {
        let padding = min_width - width;
        match block.align {
            Align::Left => (0, padding),
            Align::Right => (padding, 0),
            Align::Center => (padding / 2, padding / 2 + padding % 2),
        }
    };
    (width, x_offset, width + x_offset + x_append)
}

fn status_layout(blocks: &[Block], max_width: i32, symbol: Option<i32>, measure: &dyn Measure) -> (Vec<BlockLayout>, i32) {
    let mut short = vec![false; blocks.len()];
    let total = |short: &[bool]| -> i32 {
        let mut width = 0;
        for (i, block) in blocks.iter().enumerate() {
            let (_, _, full) = block_size(block, short[i], measure);
            if full == 0 {
                continue;
            }
            width += full;
            if i + 1 < blocks.len() {
                width += separator_block_width(block, symbol);
            }
        }
        width
    };
    // Switch blocks to their short text, first to last, until the line fits. Blocks sharing a name switch together.
    let mut width = total(&short);
    for i in 0..blocks.len() {
        if width < max_width {
            break;
        }
        let name = &blocks[i].name;
        for j in 0..blocks.len() {
            let same = j == i || (name.is_some() && blocks[j].name == *name);
            if same && blocks[j].short_text.is_some() {
                short[j] = true;
            }
        }
        width = total(&short);
    }

    let mut layouts = Vec::new();
    let mut x = 0;
    for (i, block) in blocks.iter().enumerate() {
        let (w, x_offset, full_width) = block_size(block, short[i], measure);
        if full_width == 0 {
            continue;
        }
        let mut layout = BlockLayout {
            index: i,
            short: short[i],
            x,
            width: w,
            x_offset,
            full_width,
            separator_x: None,
            separator_end: x + full_width,
        };
        x += full_width;
        if i + 1 < blocks.len() {
            let sep = separator_block_width(block, symbol);
            x += sep;
            if block.separator && sep > 0 {
                layout.separator_x = Some(x - (sep / 2 + sep % 2));
            }
            layout.separator_end = x;
        }
        layouts.push(layout);
    }
    (layouts, width)
}

/// Lays out one bar.
pub fn layout(input: &Input, measure: &dyn Measure) -> BarLayout {
    let mut result = BarLayout::default();
    let mut x = input.padding_left;
    for (i, &text_width) in input.workspaces.iter().enumerate() {
        let width = button_width(text_width, input.min_width);
        result.workspaces.push(Button { x, width, text_width });
        x += width;
        if i + 1 < input.workspaces.len() {
            x += WS_SPACING;
        }
    }
    if let Some(text_width) = input.mode {
        x += WS_SPACING;
        let width = button_width(text_width, input.min_width);
        result.mode = Some(Button { x, width, text_width });
        x += width;
    }

    let mut tray_width = 0;
    // The controls are at the very end, where they stay when tray icons come and go.
    let controls: i32 = input.controls.iter().sum();
    let tray_right = input.bar_width - controls;
    if controls > 0 {
        tray_width = controls + TRAY_LOFF + SB_HOFF;
        let mut x = tray_right;
        for &width in input.controls {
            result.controls.push(ControlLayout { x, width });
            x += width;
        }
    }
    if input.tray_icons > 0 {
        let step = input.tray_icon_size + input.tray_padding;
        let left = tray_right - input.tray_icons as i32 * step;
        tray_width = input.bar_width - left + TRAY_LOFF + SB_HOFF;
        let icons = (0..input.tray_icons).map(|i| left + i as i32 * step).collect();
        result.tray = Some(TrayLayout { icons, size: input.tray_icon_size, padding: input.tray_padding });
    }

    if !input.blocks.is_empty() {
        let hoff = if x > 0 { SB_HOFF } else { 0 };
        let max_width = (input.bar_width - x - tray_width - hoff).max(0);
        let (blocks, width) = status_layout(input.blocks, max_width, input.separator_symbol, measure);
        let visible_width = width.min(max_width);
        result.status = Some(StatusLayout {
            blocks,
            width,
            x: input.bar_width - tray_width - visible_width - input.padding_right,
            visible_width,
            clip_left: (width - max_width).max(0),
        });
    }
    result
}

impl BarLayout {
    /// What is at `x` on the bar.
    pub fn hit(&self, x: i32) -> Hit {
        if let Some(i) = self.controls.iter().position(|c| x >= c.x && x < c.x + c.width) {
            return Hit::Control(i);
        }
        // The space after an icon belongs to it, so the last one can be hit at the screen's edge.
        if let Some(tray) = &self.tray
            && let Some(i) = tray.icons.iter().position(|&left| x >= left && x < left + tray.size + tray.padding)
        {
            return Hit::Tray(i);
        }
        if let Some(status) = &self.status
            && x >= status.x
            && x < status.x + status.visible_width
        {
            let rel = x - status.x + status.clip_left;
            for b in &status.blocks {
                if rel >= b.x && rel < b.x + b.full_width {
                    return Hit::Block { index: b.index, relative_x: rel - b.x, width: b.full_width };
                }
            }
            return Hit::Status;
        }
        if let Some(i) = self.workspaces.iter().position(|b| x >= b.x && x < b.x + b.width) {
            return Hit::Workspace(i);
        }
        if self.mode.is_some_and(|b| x >= b.x && x < b.x + b.width) {
            return Hit::Mode;
        }
        Hit::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty bar without a tray.
    const EMPTY: Input = Input {
        bar_width: 0,
        padding_left: 0,
        padding_right: 0,
        workspaces: &[],
        mode: None,
        min_width: 0,
        blocks: &[],
        separator_symbol: None,
        tray_icons: 0,
        controls: &[],
        tray_icon_size: 0,
        tray_padding: 0,
    };

    /// Every character is 7 px wide; markup tags count as nothing.
    struct Mono;
    impl Measure for Mono {
        fn text_width(&self, text: &str, markup: bool) -> i32 {
            let mut n = 0;
            let mut in_tag = false;
            for c in text.chars() {
                match c {
                    '<' if markup => in_tag = true,
                    '>' if markup => in_tag = false,
                    _ if !in_tag => n += 1,
                    _ => {}
                }
            }
            n * 7
        }
    }

    fn block(text: &str) -> Block {
        Block::text(text)
    }

    #[test]
    fn height_from_font_padding_or_config() {
        assert_eq!(bar_height(13, 0, 0, 0, false), 19);
        assert_eq!(bar_height(13, 30, 0, 0, false), 30);
        assert_eq!(bar_height(13, 30, 2, 3, true), 24);
    }

    #[test]
    fn buttons_and_mode_from_the_left() {
        let input = Input {
            bar_width: 1000,
            padding_left: 2,
            padding_right: 0,
            workspaces: &[7, 14],
            mode: Some(42),
            min_width: 0,
            blocks: &[],
            separator_symbol: None,
            ..EMPTY
        };
        let l = layout(&input, &Mono);
        assert_eq!(l.workspaces, [Button { x: 2, width: 17, text_width: 7 }, Button { x: 20, width: 24, text_width: 14 }]);
        assert_eq!(l.mode, Some(Button { x: 45, width: 52, text_width: 42 }));
        assert_eq!(l.status, None);
        assert_eq!(l.hit(2), Hit::Workspace(0));
        assert_eq!(l.hit(19), Hit::Nothing);
        assert_eq!(l.hit(43), Hit::Workspace(1));
        assert_eq!(l.hit(50), Hit::Mode);
        assert_eq!(l.hit(500), Hit::Nothing);

        let wide = Input { min_width: 40, ..input };
        assert_eq!(layout(&wide, &Mono).workspaces[0].width, 40);
    }

    #[test]
    fn status_line_right_aligned_with_separators() {
        let mut blocks = vec![block("abc"), block("de"), block("f")];
        blocks[1].separator = false;
        let input = Input {
            bar_width: 500,
            padding_left: 0,
            padding_right: 5,
            workspaces: &[7],
            mode: None,
            min_width: 0,
            blocks: &blocks,
            separator_symbol: None,
            ..EMPTY
        };
        let l = layout(&input, &Mono);
        let s = l.status.clone().unwrap();
        // 21 + 9 + 14 + 9 + 7
        assert_eq!(s.width, 60);
        assert_eq!((s.x, s.visible_width, s.clip_left), (435, 60, 0));
        assert_eq!(s.blocks[0].separator_x, Some(21 + 9 - 5));
        assert_eq!(s.blocks[1].separator_x, None);
        assert_eq!(s.blocks[2].x, 53);
        assert_eq!(s.blocks[2].separator_x, None);
        assert_eq!(l.hit(435), Hit::Block { index: 0, relative_x: 0, width: 21 });
        assert_eq!(l.hit(435 + 25), Hit::Status);
        assert_eq!(l.hit(435 + 54), Hit::Block { index: 2, relative_x: 1, width: 7 });
    }

    #[test]
    fn min_width_alignment_borders_and_symbol() {
        let mut b = block("ab");
        b.min_width = Some(MinWidth::Pixels(30));
        b.align = Align::Center;
        b.border = Some("#ff0000".into());
        b.border_left = 2;
        let mut c = block("x");
        c.min_width = Some(MinWidth::Text("xxx".into()));
        c.align = Align::Right;
        let blocks = [b, c];
        let input = Input {
            bar_width: 300,
            padding_left: 0,
            padding_right: 0,
            workspaces: &[],
            mode: None,
            min_width: 0,
            blocks: &blocks,
            separator_symbol: Some(7),
            ..EMPTY
        };
        let s = layout(&input, &Mono).status.unwrap();
        // 14 + 2 + 1 borders = 17 wide, 13 padding: 6 before, 7 after.
        assert_eq!((s.blocks[0].width, s.blocks[0].x_offset, s.blocks[0].full_width), (17, 6, 30));
        // Separator block 8 + 7.
        assert_eq!(s.blocks[1].x, 45);
        assert_eq!((s.blocks[1].width, s.blocks[1].x_offset, s.blocks[1].full_width), (7, 14, 21));
        assert_eq!(s.x, 300 - 66);
    }

    #[test]
    fn switches_to_short_text_then_clips() {
        let mut a = block("aaaaaaaaaa");
        a.short_text = Some("a".into());
        a.name = Some("n".into());
        let mut b = block("bbbbbbbbbb");
        b.short_text = Some("b".into());
        b.name = Some("n".into());
        let c = block("cccccccccc");
        let blocks = [a, b, c];
        let mut input = Input {
            bar_width: 120,
            padding_left: 0,
            padding_right: 0,
            workspaces: &[],
            mode: None,
            min_width: 0,
            blocks: &blocks,
            separator_symbol: None,
            ..EMPTY
        };
        // Full: 70 + 9 + 70 + 9 + 70 = 228 > 120; both "n" blocks switch: 7 + 9 + 7 + 9 + 70 = 102.
        let s = layout(&input, &Mono).status.unwrap();
        assert!(s.blocks[0].short && s.blocks[1].short && !s.blocks[2].short);
        assert_eq!((s.width, s.clip_left, s.x), (102, 0, 18));

        input.bar_width = 50;
        let s = layout(&input, &Mono).status.unwrap();
        assert_eq!((s.width, s.visible_width, s.clip_left, s.x), (102, 50, 52, 0));
        let l = layout(&input, &Mono);
        // The visible part is the end of block c.
        assert_eq!(l.hit(49), Hit::Block { index: 2, relative_x: 69, width: 70 });
    }

    #[test]
    fn the_tray_moves_the_status_line_left() {
        let blocks = [block("abc")];
        let mut input = Input {
            bar_width: 500,
            padding_right: 5,
            workspaces: &[7],
            blocks: &blocks,
            tray_icons: 2,
            tray_icon_size: tray_icon_size(23, 2),
            tray_padding: 2,
            ..EMPTY
        };
        let l = layout(&input, &Mono);
        let tray = l.tray.clone().unwrap();
        assert_eq!((tray.icons, tray.size), (vec![458, 479], 19));
        // Like i3bar: 2 + 4 px between the tray and the status line.
        assert_eq!(l.status.clone().unwrap().x, 500 - 42 - 6 - 21 - 5);
        assert_eq!((l.hit(457), l.hit(458), l.hit(478)), (Hit::Nothing, Hit::Tray(0), Hit::Tray(0)));
        assert_eq!((l.hit(479), l.hit(499)), (Hit::Tray(1), Hit::Tray(1)));

        // 17 px of buttons and 4 + 42 + 6 px leave 16 px of the 21.
        input.bar_width = 85;
        input.padding_right = 0;
        let status = layout(&input, &Mono).status.unwrap();
        assert_eq!((status.x, status.visible_width, status.clip_left), (21, 16, 5));
        assert_eq!(tray_icon_size(10, 8), 1);
    }

    #[test]
    fn empty_blocks_take_no_space() {
        let blocks = [block("a"), block(""), block("b")];
        let input = Input {
            bar_width: 100,
            padding_left: 0,
            padding_right: 0,
            workspaces: &[],
            mode: None,
            min_width: 0,
            blocks: &blocks,
            separator_symbol: None,
            ..EMPTY
        };
        let s = layout(&input, &Mono).status.unwrap();
        assert_eq!(s.blocks.len(), 2);
        assert_eq!(s.width, 7 + 9 + 7);
        assert_eq!(s.blocks[1].index, 2);
    }
}
