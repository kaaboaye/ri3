//! What each output shows: windows from the tree in stacking order, plus i3-style borders and titlebars.

use std::collections::HashMap;

use ri3_tree::con::{BorderStyle, ConKind, Layout};
use ri3_tree::{ConId, Owner, Rect, Tree};
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::{AsRenderElements, Kind};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::output::Output;
use smithay::utils::{Physical, Point, Rectangle, Scale};

use smithay::wayland::shell::wlr_layer::Layer;

use crate::layer_shell::push_layer_elements;
use crate::text::{Text, TextBuffer};
use crate::windows::Windows;

smithay::backend::renderer::element::render_elements! {
    pub OutputElements<R> where R: ImportAll + ImportMem;
    Surface=WaylandSurfaceRenderElement<R>,
    Solid=SolidColorRenderElement,
    Text=MemoryRenderBufferRenderElement<R>,
}

/// A decoration piece before it is turned into a renderer-specific element.
pub enum Deco {
    Solid(SolidColorRenderElement),
    /// Text at an output-local physical position, covering a logical size.
    Text(TextBuffer, Point<i32, Physical>, (i32, i32)),
}

/// Maps the global logical coordinates of the tree to an output's physical pixels: the output's top-left
/// corner and its scale.
#[derive(Debug, Clone, Copy)]
pub struct Origin {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
}

impl Origin {
    pub fn point(&self, x: i32, y: i32) -> Point<i32, Physical> {
        let s = self.scale;
        (((x - self.x) as f64 * s).round() as i32, ((y - self.y) as f64 * s).round() as i32).into()
    }

    /// A logical rectangle in physical pixels. Both corners are rounded, so rectangles that touch in logical
    /// space still touch at fractional scales.
    pub fn rect(&self, r: Rect) -> Rectangle<i32, Physical> {
        let top_left = self.point(r.x, r.y);
        let bottom_right = self.point(r.x + r.width, r.y + r.height);
        Rectangle::from_extremities(top_left, bottom_right)
    }
}

/// One i3 `client.*` color class.
#[derive(Debug, Clone, Copy)]
pub struct ColorClass {
    pub border: [f32; 4],
    pub background: [f32; 4],
    pub text: [f32; 4],
    pub indicator: [f32; 4],
    pub child_border: [f32; 4],
}

fn hex(rgb: u32) -> [f32; 4] {
    [((rgb >> 16) & 0xff) as f32 / 255.0, ((rgb >> 8) & 0xff) as f32 / 255.0, (rgb & 0xff) as f32 / 255.0, 1.0]
}

#[derive(Debug, Clone, Copy)]
pub struct Colors {
    pub focused: ColorClass,
    pub focused_inactive: ColorClass,
    pub unfocused: ColorClass,
    pub urgent: ColorClass,
}

impl Default for Colors {
    /// i3's default colors.
    fn default() -> Colors {
        let class = |b, bg, t, i, c| ColorClass {
            border: hex(b),
            background: hex(bg),
            text: hex(t),
            indicator: hex(i),
            child_border: hex(c),
        };
        Colors {
            focused: class(0x4c7899, 0x285577, 0xffffff, 0x2e9ef4, 0x285577),
            focused_inactive: class(0x333333, 0x5f676a, 0xffffff, 0x484e50, 0x5f676a),
            unfocused: class(0x333333, 0x222222, 0x888888, 0x292d2e, 0x222222),
            urgent: class(0x2f343a, 0x900000, 0xffffff, 0x900000, 0x900000),
        }
    }
}

/// Solid color buffers reused across frames, so damage tracking only repaints what changed.
#[derive(Default)]
pub struct Decorations {
    buffers: HashMap<(ConId, u8), SolidColorBuffer>,
    used: Vec<(ConId, u8)>,
}

impl Decorations {
    fn rect(&mut self, key: (ConId, u8), r: Rect, color: [f32; 4], origin: Origin, out: &mut Vec<Deco>) {
        if r.width <= 0 || r.height <= 0 {
            return;
        }
        // Sized in physical pixels, so the element is drawn at scale 1.
        let physical = origin.rect(r);
        let size = (physical.size.w, physical.size.h);
        let buffer = self.buffers.entry(key).or_insert_with(|| SolidColorBuffer::new(size, color));
        buffer.update(size, color);
        self.used.push(key);
        out.push(Deco::Solid(SolidColorRenderElement::from_buffer(
            buffer,
            physical.loc,
            Scale::from(1.0),
            1.0,
            Kind::Unspecified,
        )));
    }

    /// Forgets buffers of containers that were not drawn this frame.
    fn finish_frame(&mut self) {
        let used = std::mem::take(&mut self.used);
        self.buffers.retain(|k, _| used.contains(k));
    }
}

/// Everything the renderer needs, borrowed from the compositor state.
pub struct Scene<'a> {
    pub tree: &'a Tree,
    pub windows: &'a Windows,
    pub decorations: &'a mut Decorations,
    pub colors: &'a Colors,
    pub text: &'a mut Text,
    pub font: Option<&'a str>,
    /// While the session is locked only lock surfaces are drawn.
    pub lock: &'a crate::lock::Lock,
    /// Drag indicators, above everything.
    pub overlays: &'a [(Rect, [f32; 4])],
}

impl Scene<'_> {
    fn color_class(&self, con: ConId) -> ColorClass {
        let tree = self.tree;
        let c = tree.get(con);
        let focused = tree.focused(&Owner::User);
        if c.urgent {
            self.colors.urgent
        } else if focused == Some(con) || focused.is_some_and(|f| tree.has_ancestor(f, con)) {
            self.colors.focused
        } else if c.parent.is_some_and(|p| tree.get(p).focus.first() == Some(&con)) {
            self.colors.focused_inactive
        } else {
            self.colors.unfocused
        }
    }

    /// Borders and the in-frame titlebar of a window container.
    fn window_decorations(&mut self, con: ConId, origin: Origin, out: &mut Vec<Deco>) {
        let tree = self.tree;
        let c = tree.get(con);
        let style = tree.effective_border_style(con);
        if style == BorderStyle::None {
            return;
        }
        let colors = self.color_class(con);
        let r = c.rect;
        let w = c.window_rect;
        let only_child = c.parent.is_some_and(|p| {
            let p = tree.get(p);
            p.nodes.len() == 1 && p.kind != ConKind::FloatingCon
        });
        let parent_layout = c.parent.map(|p| tree.get(p).layout);
        let indicator_right = only_child && parent_layout == Some(Layout::SplitH);
        let indicator_bottom = only_child && parent_layout == Some(Layout::SplitV);
        let deco = &mut *self.decorations;

        // Left, right, bottom, and (pixel style) top border around the window.
        deco.rect((con, 0), Rect::new(r.x, r.y + w.y, w.x, w.height), colors.child_border, origin, out);
        let right_color = if indicator_right { colors.indicator } else { colors.child_border };
        deco.rect(
            (con, 1),
            Rect::new(r.x + w.x + w.width, r.y + w.y, r.width - (w.x + w.width), w.height),
            right_color,
            origin,
            out,
        );
        let bottom_color = if indicator_bottom { colors.indicator } else { colors.child_border };
        deco.rect(
            (con, 2),
            Rect::new(r.x, r.y + w.y + w.height, r.width, r.height - (w.y + w.height)),
            bottom_color,
            origin,
            out,
        );
        if tree.draws_deco_into_frame(con) {
            let title = Rect::new(r.x, r.y, r.width, tree.settings.deco_height);
            self.titlebar(con, title, colors, origin, out);
        } else {
            self.decorations.rect((con, 3), Rect::new(r.x, r.y, r.width, w.y), colors.child_border, origin, out);
        }
    }

    /// A titlebar or tab: background plus a 1px border, like i3 draws it.
    fn titlebar(&mut self, con: ConId, t: Rect, colors: ColorClass, origin: Origin, out: &mut Vec<Deco>) {
        // Text first: elements are listed front to back.
        let title = self.title_of(con);
        let padding = 2;
        let size = (t.width - 2 * padding, t.height - 2);
        if let Some(text) = self.text.render(&title, self.font, colors.text, size.0, size.1, origin.scale) {
            out.push(Deco::Text(text, origin.point(t.x + padding, t.y + 1), size));
        }
        let deco = &mut *self.decorations;
        deco.rect((con, 4), Rect::new(t.x, t.y, t.width, 1), colors.border, origin, out);
        deco.rect((con, 5), Rect::new(t.x, t.y + t.height - 1, t.width, 1), colors.border, origin, out);
        deco.rect((con, 6), Rect::new(t.x, t.y + 1, 1, t.height - 2), colors.border, origin, out);
        deco.rect((con, 7), Rect::new(t.x + t.width - 1, t.y + 1, 1, t.height - 2), colors.border, origin, out);
        deco.rect((con, 8), Rect::new(t.x + 1, t.y + 1, t.width - 2, t.height - 2), colors.background, origin, out);
    }

    /// Tabs or stack titles of a tabbed/stacked container.
    /// The text of a titlebar: the window title (through `title_format`), or for split containers i3's
    /// layout summary like `H[foot V[foot foot]]`.
    fn title_of(&self, con: ConId) -> String {
        let tree = self.tree;
        let c = tree.get(con);
        if let Some(w) = &c.window {
            let title = w.title.clone().unwrap_or_default();
            return match &c.title_format {
                Some(f) => f
                    .replace("%title", &title)
                    .replace("%class", w.class.as_deref().unwrap_or(""))
                    .replace("%instance", w.instance.as_deref().unwrap_or("")),
                None => title,
            };
        }
        let prefix = match c.layout {
            Layout::SplitH => "H",
            Layout::SplitV => "V",
            Layout::Stacked => "S",
            Layout::Tabbed => "T",
            _ => "",
        };
        let inner: Vec<String> = c
            .nodes
            .iter()
            .map(|&child| {
                let ch = tree.get(child);
                match &ch.window {
                    Some(w) => w.class.clone().unwrap_or_default(),
                    None => self.title_of(child),
                }
            })
            .collect();
        format!("{prefix}[{}]", inner.join(" "))
    }

    fn container_tabs(&mut self, con: ConId, origin: Origin, out: &mut Vec<Deco>) {
        let tree = self.tree;
        let c = tree.get(con);
        for &child in &c.nodes {
            let d = tree.get(child).deco_rect;
            if d.height <= 1 {
                continue;
            }
            let colors = self.color_class(child);
            let abs = Rect::new(c.rect.x + d.x, c.rect.y + d.y, d.width, d.height);
            self.titlebar(child, abs, colors, origin, out);
        }
    }

    fn add_window<R>(&mut self, renderer: &mut R, con: ConId, origin: Origin, elements: &mut Vec<OutputElements<R>>)
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Send + Clone + Texture + 'static,
    {
        let tree = self.tree;
        let c = tree.get(con);
        let Some(window) = c.window.as_ref().and_then(|w| w.id).and_then(|id| self.windows.get(id)) else {
            return;
        };
        let abs = (c.rect.x + c.window_rect.x - window.geometry().loc.x, c.rect.y + c.window_rect.y - window.geometry().loc.y);
        let loc = origin.point(abs.0, abs.1);
        let surfaces: Vec<WaylandSurfaceRenderElement<R>> =
            window.render_elements(renderer, loc, Scale::from(origin.scale), 1.0);
        elements.extend(surfaces.into_iter().map(OutputElements::Surface));
        let mut decos = Vec::new();
        self.window_decorations(con, origin, &mut decos);
        push_decos(renderer, decos, elements);
    }

    /// The elements of `output`, front to back.
    pub fn output_elements<R>(&mut self, renderer: &mut R, output: &Output) -> Vec<OutputElements<R>>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Send + Clone + Texture + 'static,
    {
        if self.lock.locked {
            return self.lock.output_elements(renderer, output);
        }
        let tree = self.tree;
        let Some(out_con) = tree.output_by_name(&output.name()) else { return Vec::new() };
        let rect = tree.get(out_con).rect;
        let origin = Origin { x: rect.x, y: rect.y, scale: output.current_scale().fractional_scale() };
        let Some(ws) = tree.visible_workspace(out_con) else { return Vec::new() };
        let mut elements: Vec<OutputElements<R>> = Vec::new();
        let fullscreen = tree.fullscreen_covering(ws);

        // Drag indicators in front of everything, like i3's override-redirect indicator windows.
        let mut overlays = Vec::new();
        for (i, &(r, color)) in self.overlays.iter().enumerate() {
            self.decorations.rect((ConId(u64::MAX - i as u64), 0), r, color, origin, &mut overlays);
        }
        push_decos(renderer, overlays, &mut elements);

        // Layer surfaces in front of windows: overlay ones always, top ones unless a fullscreen window covers them.
        push_layer_elements(renderer, output, Layer::Overlay, &mut elements);
        if fullscreen.is_none() {
            push_layer_elements(renderer, output, Layer::Top, &mut elements);
        }

        // X11 menus and tooltips above everything.
        let unmanaged = crate::xwayland::unmanaged_elements(self.windows, renderer, tree.get(out_con).rect);
        elements.extend(unmanaged.into_iter().map(OutputElements::Surface));

        // Floating windows on top, last in the list is topmost.
        for &f in tree.get(ws).floating_nodes.iter().rev() {
            if fullscreen.is_some() && !tree.get(f).mapped {
                continue;
            }
            for con in tree.windows_below(f) {
                if tree.is_window_visible(con) {
                    self.add_window(renderer, con, origin, &mut elements);
                }
            }
        }

        // Tiling windows and container tabs.
        let mut stack = vec![ws];
        while let Some(con) = stack.pop() {
            let c = tree.get(con);
            if !c.mapped {
                continue;
            }
            if c.window.is_some() {
                if tree.is_window_visible(con) {
                    self.add_window(renderer, con, origin, &mut elements);
                }
                continue;
            }
            if matches!(c.layout, Layout::Tabbed | Layout::Stacked) && matches!(c.kind, ConKind::Con | ConKind::Workspace) {
                let visible = tree.descend_focused(con);
                if tree.is_window_visible(visible) || !tree.get(visible).is_leaf() {
                    let mut tabs = Vec::new();
                    self.container_tabs(con, origin, &mut tabs);
                    push_decos(renderer, tabs, &mut elements);
                }
            }
            stack.extend(c.nodes.iter().copied());
        }

        // Layer surfaces behind the windows.
        push_layer_elements(renderer, output, Layer::Bottom, &mut elements);
        push_layer_elements(renderer, output, Layer::Background, &mut elements);
        elements
    }

    pub fn finish_frame(&mut self) {
        self.decorations.finish_frame();
        self.text.finish_frame();
    }
}

fn push_decos<R>(renderer: &mut R, decos: Vec<Deco>, elements: &mut Vec<OutputElements<R>>)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    for deco in decos {
        match deco {
            Deco::Solid(e) => elements.push(OutputElements::Solid(e)),
            Deco::Text(text, loc, size) => {
                // The whole buffer (physical pixels) drawn over the logical size.
                let src = Rectangle::from_size((text.size.0 as f64, text.size.1 as f64).into());
                let element = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc.to_f64(),
                    &text.buffer,
                    None,
                    Some(src),
                    Some(size.into()),
                    Kind::Unspecified,
                );
                match element {
                    Ok(e) => elements.push(OutputElements::Text(e)),
                    Err(err) => tracing::warn!(?err, "failed to upload title text"),
                }
            }
        }
    }
}
