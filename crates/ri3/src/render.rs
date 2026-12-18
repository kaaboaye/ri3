//! Draws what the current layout says each output shows: windows, i3-style borders and titlebars, and the layer
//! surfaces around them.

use std::collections::HashMap;
use std::rc::Rc;

use ri3_config::config::{Config, TitleAlign};
use ri3_tree::snapshot::{Item, Role, Side, Snapshot, Title};
use ri3_tree::{ConId, Rect};
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::utils::{CropRenderElement, RescaleRenderElement};
use smithay::backend::renderer::element::{Element, Kind};
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::desktop::{PopupManager, Window};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::wlr_layer::Layer;

use crate::closing::ClosingWindows;
use crate::icons::Icons;
use crate::layer_shell::push_layer_elements;
use crate::text::{Text, TextBuffer};
use crate::windows::Windows;

smithay::backend::renderer::element::render_elements! {
    pub OutputElements<R> where R: ImportAll + ImportMem;
    Surface=WaylandSurfaceRenderElement<R>,
    Solid=SolidColorRenderElement,
    Text=MemoryRenderBufferRenderElement<R>,
    Closing=TextureRenderElement<R::TextureId>,
    Cut=CropRenderElement<WaylandSurfaceRenderElement<R>>,
    Stretched=RescaleRenderElement<CropRenderElement<WaylandSurfaceRenderElement<R>>>,
}

/// A decoration piece before it is turned into a renderer-specific element.
pub enum Deco {
    Solid(SolidColorRenderElement),
    /// Text or an icon at an output-local physical position, covering a logical size.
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

#[derive(Debug, Clone, Copy)]
pub struct Colors {
    pub focused: ColorClass,
    pub focused_tab_title: ColorClass,
    pub focused_inactive: ColorClass,
    pub unfocused: ColorClass,
    pub urgent: ColorClass,
}

impl Colors {
    fn of(&self, role: Role) -> ColorClass {
        match role {
            Role::Focused => self.focused,
            Role::FocusedTabTitle => self.focused_tab_title,
            Role::FocusedInactive => self.focused_inactive,
            Role::Unfocused => self.unfocused,
            Role::Urgent => self.urgent,
        }
    }
}

/// Solid color buffers reused across frames (LRU), so damage tracking only repaints what changed and
/// switching workspaces or tabs keeps existing buffers and their element ids alive.
const MAX_CACHED_DECOS: usize = 512;

#[derive(Default)]
pub struct Decorations {
    buffers: HashMap<DecoKey, (SolidColorBuffer, u64)>,
    frame: u64,
}

/// One rectangle of a container's decoration on one output (a floating window can reach over two, with
/// different scales).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DecoKey {
    output: ConId,
    con: ConId,
    part: Part,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Border(Side),
    TitleBorder,
    TitleTop,
    TitleBottom,
    TitleLeft,
    TitleRight,
    TitleBackground,
    /// The n-th drag indicator.
    Overlay(usize),
}

impl Decorations {
    fn rect(&mut self, key: DecoKey, r: Rect, color: [f32; 4], origin: Origin, out: &mut Vec<Deco>) {
        if r.width <= 0 || r.height <= 0 {
            return;
        }
        // Sized in physical pixels, so the element is drawn at scale 1.
        let physical = origin.rect(r);
        let size = (physical.size.w, physical.size.h);
        let frame = self.frame;
        let (buffer, last_used) =
            self.buffers.entry(key).or_insert_with(|| (SolidColorBuffer::new(size, color), frame));
        buffer.update(size, color);
        *last_used = frame;
        out.push(Deco::Solid(SolidColorRenderElement::from_buffer(
            buffer,
            physical.loc,
            Scale::from(1.0),
            1.0,
            Kind::Unspecified,
        )));
    }

    /// Evicts oldest unused buffers once the cache exceeds [`MAX_CACHED_DECOS`].
    fn finish_frame(&mut self) {
        self.frame += 1;
        if self.buffers.len() > MAX_CACHED_DECOS {
            let mut stamps: Vec<u64> = self.buffers.values().map(|(_, last)| *last).collect();
            stamps.sort_unstable();
            let cutoff = stamps[stamps.len() - MAX_CACHED_DECOS / 2];
            self.buffers.retain(|_, (_, last)| *last >= cutoff);
        }
    }
}

/// Everything the renderer needs, borrowed from the compositor state.
pub struct Scene<'a> {
    /// The layout on screen, which can be older than the tree's (see [`crate::layout`]).
    pub layout: Rc<Snapshot>,
    pub windows: &'a Windows,
    pub closing: &'a ClosingWindows,
    pub decorations: &'a mut Decorations,
    pub colors: &'a Colors,
    pub text: &'a mut Text,
    pub icons: &'a mut Icons,
    pub config: &'a Config,
    /// While the session is locked only lock surfaces are drawn.
    pub lock: &'a crate::lock::Lock,
    /// Drag indicators, above everything.
    pub overlays: &'a [(Rect, [f32; 4])],
    /// Surfaces above everything, front to back, with their absolute logical position.
    pub above: Vec<crate::above::Above<'a>>,
    /// The question on the screen, above everything. Not part of screen casts.
    pub prompts: Option<&'a mut crate::prompt::Prompts>,
    /// Windows give back the shared memory buffers ri3 could not at their commit once they are drawn
    /// ([`crate::backend::Backend::releases_shm_early`]).
    pub release_shm: bool,
}

/// Horizontal space at both ends of a titlebar, like in i3.
const TITLE_PADDING: i32 = 2;

impl Scene<'_> {
    /// A titlebar or tab: background, a 1px border, icon, title and marks, placed like i3 does.
    fn title(&mut self, t: &Title, output: ConId, origin: Origin, out: &mut Vec<Deco>) {
        let colors = self.colors.of(t.role);
        let font = self.config.font.as_deref();
        let align = self.config.title_align;
        let r = t.rect;

        // Text and icon first: elements are listed front to back.
        let text_height = r.height - 2;
        let mut marks_width = 0;
        if self.config.show_marks && !t.marks.is_empty() {
            let width = self.text.width(&t.marks, font);
            let x = if align == TitleAlign::Right { TITLE_PADDING } else { r.width - width - TITLE_PADDING };
            if let Some(text) = self.text.render(&t.marks, font, colors.text, width, text_height, origin.scale) {
                out.push(Deco::Text(text, origin.point(r.x + x, r.y + 1), (width, text_height)));
            }
            marks_width = width + TITLE_PADDING;
        }

        let icon_size = (r.height - 2).max(0);
        let icon = t.icon.as_ref().filter(|i| icon_size + 2 * i.padding < r.width).and_then(|i| {
            let pixels = (f64::from(icon_size) * origin.scale).round() as u32;
            self.icons.get_for(i.window, i.x11_id, i.app.as_deref(), pixels).map(|icon| (icon, i.padding))
        });
        let icon_space = icon.as_ref().map_or(0, |(_, padding)| icon_size + 2 * padding);
        let available = r.width - 2 * TITLE_PADDING - icon_space - marks_width;
        let text_width = self.text.width(&t.text, font).min(available);
        let title_x = match align {
            TitleAlign::Left => TITLE_PADDING + icon_space,
            TitleAlign::Center | TitleAlign::Right => {
                let free = r.width - marks_width - icon_space - text_width;
                let x = if align == TitleAlign::Center { (free / 2).max(TITLE_PADDING) + icon_space } else { free + marks_width - TITLE_PADDING };
                x.max(TITLE_PADDING)
            }
        };
        if let Some((icon, padding)) = icon {
            // The icon comes before the title, and after it when titles are aligned to the right.
            let x = match align {
                TitleAlign::Right => r.width - TITLE_PADDING - padding - icon_size,
                _ => title_x - padding - icon_size,
            };
            out.push(Deco::Text(icon, origin.point(r.x + x, r.y + 1), (icon_size, icon_size)));
        }
        // Size the buffer to the rendered text (with a small margin for italic overhang), not the full titlebar width:
        // avoids re-rasterizing on every resize and skips blending empty pixels across the rest of the bar.
        let remaining = (r.width - TITLE_PADDING - title_x).min(available);
        let drawn_width = if text_width > 0 { (text_width + 2).min(remaining) } else { 0 };
        if let Some(text) = self.text.render(&t.text, font, colors.text, drawn_width, text_height, origin.scale) {
            out.push(Deco::Text(text, origin.point(r.x + title_x, r.y + 1), (drawn_width, text_height)));
        }

        let key = |part| DecoKey { output, con: t.con, part };
        let deco = &mut *self.decorations;
        if colors.background[3] >= 1.0 && r.width > 2 && r.height > 2 {
            // Front to back: opaque inner background occludes the full-size border rect behind it,
            // letting damage tracking paint only the 1px rim in a single element instead of four.
            if colors.border == colors.background {
                deco.rect(key(Part::TitleBackground), r, colors.background, origin, out);
            } else {
                let inner = Rect::new(r.x + 1, r.y + 1, r.width - 2, r.height - 2);
                deco.rect(key(Part::TitleBackground), inner, colors.background, origin, out);
                deco.rect(key(Part::TitleBorder), r, colors.border, origin, out);
            }
        } else {
            deco.rect(key(Part::TitleTop), Rect::new(r.x, r.y, r.width, 1), colors.border, origin, out);
            deco.rect(key(Part::TitleBottom), Rect::new(r.x, r.y + r.height - 1, r.width, 1), colors.border, origin, out);
            deco.rect(key(Part::TitleLeft), Rect::new(r.x, r.y + 1, 1, r.height - 2), colors.border, origin, out);
            deco.rect(key(Part::TitleRight), Rect::new(r.x + r.width - 1, r.y + 1, 1, r.height - 2), colors.border, origin, out);
            let inner = Rect::new(r.x + 1, r.y + 1, r.width - 2, r.height - 2);
            deco.rect(key(Part::TitleBackground), inner, colors.background, origin, out);
        }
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
        let layout = self.layout.clone();
        let output_name = crate::outputs::output_name(output);
        let Some(shown) = layout.output(output_name) else { return Vec::new() };
        let origin = Origin { x: shown.rect.x, y: shown.rect.y, scale: output.current_scale().fractional_scale() };
        let mut elements: Vec<OutputElements<R>> = Vec::with_capacity(shown.items.len() * 2 + 8);
        // Prompts and active-session banners stay in front of drag icons and IM popups so clients cannot cover them.
        if let Some(prompts) = self.prompts.as_deref_mut() {
            let font = self.config.font.as_deref();
            elements.extend(prompts.elements(renderer, output_name, shown.rect, origin, self.text, font));
        }
        for (surface, at) in &self.above {
            let at = (*at - Point::from((f64::from(origin.x), f64::from(origin.y)))).to_physical(origin.scale).to_i32_round();
            elements.extend(render_elements_from_surface_tree(renderer, surface, at, origin.scale, 1.0, Kind::Unspecified));
        }

        // Drag indicators in front of everything, like i3's override-redirect indicator windows.
        let mut decos = Vec::with_capacity(8);
        for (i, &(r, color)) in self.overlays.iter().enumerate() {
            let key = DecoKey { output: shown.output, con: shown.output, part: Part::Overlay(i) };
            self.decorations.rect(key, r, color, origin, &mut decos);
        }
        push_decos(renderer, &mut decos, &mut elements);

        // Layer surfaces in front of windows: overlay ones always, top ones unless a fullscreen window covers them.
        push_layer_elements(renderer, output, Layer::Overlay, &mut elements);
        if !shown.fullscreen {
            push_layer_elements(renderer, output, Layer::Top, &mut elements);
        }

        // X11 menus and tooltips above all windows.
        let unmanaged = crate::xwayland::unmanaged_elements(self.windows, renderer, shown.rect, origin);
        elements.extend(unmanaged.into_iter().map(OutputElements::Surface));

        // Nobody knows yet how large these windows are.
        let unborn: Vec<ConId> = layout.windows.iter().filter(|p| self.windows.is_unborn(p)).map(|p| p.con).collect();
        for item in &shown.items {
            if unborn.contains(&item.con()) {
                continue;
            }
            match item {
                Item::Window { window, rect, .. } => {
                    if let Some(closed) = self.closing.get(*window) {
                        let at = origin.point(rect.x - closed.offset.x, rect.y - closed.offset.y);
                        let contents = closed.elements::<R>(at, origin.scale);
                        elements.extend(contents.into_iter().map(OutputElements::Closing));
                    } else if let Some(window) = self.windows.get(*window) {
                        push_window(renderer, window, *rect, origin, shown.fullscreen, self.release_shm, &mut elements);
                    }
                }
                Item::Border { con, side, rect, role } => {
                    let colors = self.colors.of(*role);
                    let color = match side {
                        Side::IndicatorRight | Side::IndicatorBottom => colors.indicator,
                        _ => colors.child_border,
                    };
                    let key = DecoKey { output: shown.output, con: *con, part: Part::Border(*side) };
                    self.decorations.rect(key, *rect, color, origin, &mut decos);
                }
                Item::Title(title) => self.title(title, shown.output, origin, &mut decos),
            }
            push_decos(renderer, &mut decos, &mut elements);
        }

        // Layer surfaces behind the windows.
        push_layer_elements(renderer, output, Layer::Bottom, &mut elements);
        push_layer_elements(renderer, output, Layer::Background, &mut elements);
        elements
    }

    pub fn finish_frame(&mut self) {
        self.decorations.finish_frame();
    }
}

/// How large a window's contents are. That is not the size it was given while it has not drawn that.
fn drawn_size(window: &Window) -> Size<i32, Logical> {
    match window.x11_surface() {
        // Its geometry is what it was given.
        Some(_) => window
            .wl_surface()
            .and_then(|surface| with_renderer_surface_state(&surface, |state| state.surface_size()).flatten())
            .unwrap_or_default(),
        None => window.geometry().size,
    }
}

/// Whether a window's contents reach over the edge of `rect`, its place in the layout: it has not drawn a smaller size
/// yet, or cannot be that small. What is outside is neither drawn nor clickable.
pub fn is_cut_off(window: &Window, rect: Rect) -> bool {
    let drawn = drawn_size(window);
    drawn.w > rect.width || drawn.h > rect.height
}

/// A window with its popups, `rect` being its place. A fullscreen window is offered for direct scanout: when nothing is
/// in front of it, the display shows its buffer as it is, without the GPU copying it first. With `release`, shared memory
/// buffers ri3 could not give back at their commit (after a restart, while a second GPU was still to draw its first
/// picture) go back to the client now that the renderer has them ([`crate::backend::release_shm`]).
#[allow(clippy::too_many_arguments, reason = "a window, its place and how to draw it")]
pub fn push_window<R>(
    renderer: &mut R,
    window: &Window,
    rect: Rect,
    origin: Origin,
    fullscreen: bool,
    release: bool,
    elements: &mut Vec<OutputElements<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    let Some(surface) = window.wl_surface() else { return };
    let offset = window.geometry().loc;
    let (location, scale) = (origin.point(rect.x - offset.x, rect.y - offset.y), origin.scale);
    let kind = if fullscreen { Kind::ScanoutCandidate } else { Kind::Unspecified };
    if window.toplevel().is_some() {
        for (popup, offset) in PopupManager::popups_for_surface(&surface) {
            let offset = window.geometry().loc + offset - popup.geometry().loc;
            let at = location + offset.to_physical_precise_round(scale);
            elements.extend(render_elements_from_surface_tree(renderer, popup.wl_surface(), at, scale, 1.0, Kind::Unspecified));
            if release {
                crate::backend::release_shm(renderer, popup.wl_surface());
            }
        }
    }
    if release {
        crate::backend::release_shm(renderer, &surface);
    }
    if !is_cut_off(window, rect) {
        elements.extend(render_elements_from_surface_tree(renderer, &surface, location, scale, 1.0, kind));
    } else {
        let surfaces: Vec<WaylandSurfaceRenderElement<R>> =
            render_elements_from_surface_tree(renderer, &surface, location, scale, 1.0, Kind::Unspecified);
        let cut = surfaces.into_iter().filter_map(|s| CropRenderElement::from_element(s, scale, origin.rect(rect)));
        elements.extend(cut.map(OutputElements::Cut));
    }
    // It may be smaller than its place because that is how it wants to be. If it has just not drawn that size yet (X11
    // windows always take what they are given), its last column and row fill the rest meanwhile: most windows have their
    // background there.
    let asked = window.toplevel().map(|t| t.with_committed_state(|state| state.and_then(|s| s.size)));
    if asked != Some(Some((rect.width, rect.height).into())) {
        let drawn = drawn_size(window);
        let contents = origin.rect(Rect::new(rect.x, rect.y, drawn.w.min(rect.width), drawn.h.min(rect.height)));
        push_stretched_edges(renderer, &surface, location, scale, contents, origin.rect(rect), elements);
    }
}

/// Fills what `contents` (the part of a window that is drawn) leaves free on the right and at the bottom of `place`.
fn push_stretched_edges<R>(
    renderer: &mut R,
    surface: &WlSurface,
    location: Point<i32, Physical>,
    scale: f64,
    contents: Rectangle<i32, Physical>,
    place: Rectangle<i32, Physical>,
    elements: &mut Vec<OutputElements<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    let free = place.size - contents.size;
    if contents.is_empty() || (free.w <= 0 && free.h <= 0) {
        return;
    }
    // The pixel in the corner next to the free space, and how far it reaches into it. Not quite the last one: enlarging
    // that would mix in what is beyond the edge.
    let inset = 1 + scale.ceil() as i32;
    let corner = Point::from(((contents.size.w - inset).max(0), (contents.size.h - inset).max(0)));
    let left = contents.size - Size::from((corner.x, corner.y));
    let reach = (f64::from(free.w.max(0) + left.w), f64::from(free.h.max(0) + left.h));
    let corner = contents.loc + corner;
    let right = (Rectangle::new((corner.x, contents.loc.y).into(), (1, contents.size.h).into()), (reach.0, 1.0));
    let bottom = (Rectangle::new((contents.loc.x, corner.y).into(), (contents.size.w, 1).into()), (1.0, reach.1));
    let both = (Rectangle::new(corner, (1, 1).into()), reach);
    for (edge, stretch) in [(right, free.w > 0), (bottom, free.h > 0), (both, free.w > 0 && free.h > 0)]
        .into_iter()
        .filter_map(|(edge, needed)| needed.then_some(edge))
    {
        let surfaces: Vec<WaylandSurfaceRenderElement<R>> =
            render_elements_from_surface_tree(renderer, surface, location, scale, 1.0, Kind::Unspecified);
        let on_top = surfaces.into_iter().find(|s| s.geometry(scale.into()).contains(corner));
        let Some(strip) = on_top.and_then(|s| CropRenderElement::from_element(s, scale, edge)) else { return };
        elements.push(OutputElements::Stretched(RescaleRenderElement::from_element(strip, edge.loc, stretch)));
    }
}

/// Moves finished decorations over to `elements`.
pub fn push_decos<R>(renderer: &mut R, decos: &mut Vec<Deco>, elements: &mut Vec<OutputElements<R>>)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    for deco in decos.drain(..) {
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
