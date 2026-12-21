//! Draws what the current layout says each output shows: windows, i3-style borders and titlebars, and the layer
//! surfaces around them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ri3_config::config::{Config, TitleAlign};
use ri3_tree::snapshot::{Item, OutputLayout, Role, Side, Snapshot, Title, TitleIcon};
use ri3_tree::{ConId, Rect};
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement};
use smithay::backend::renderer::element::{Element, Kind};
use smithay::backend::renderer::utils::{CommitCounter, RendererSurfaceStateUserData, with_renderer_surface_state};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::desktop::{PopupManager, Window};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::compositor::{TraversalAction, with_states, with_surface_tree_downward};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::wlr_layer::Layer;
use smithay::wayland::shm::with_buffer_contents;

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
    Stretched=RescaleRenderElement<RelocateRenderElement<CropRenderElement<WaylandSurfaceRenderElement<R>>>>,
}

/// A decoration piece before it is turned into a renderer-specific element.
#[derive(Clone)]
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
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorClass {
    pub border: [f32; 4],
    pub background: [f32; 4],
    pub text: [f32; 4],
    pub indicator: [f32; 4],
    pub child_border: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colors {
    /// `client.background`: fills a window's place while the window has nothing to show yet.
    pub background: [f32; 4],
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
    buffers: HashMap<DecoKey, (SolidColorBuffer, u64), foldhash::fast::RandomState>,
    frame: u64,
    /// The borders and titles of each output as its last frame had them.
    drawn: HashMap<ConId, Drawn, foldhash::fast::RandomState>,
    /// The buffers [`Decorations::rect`] used, while borders and titles are put together to be kept.
    used: Option<Vec<DecoKey>>,
}

/// The borders and titles of an output, kept while what they are made of stays the same: a frame that only shows a new
/// picture of a window (a key typed, a clock) takes them as they are instead of placing every rectangle, text and icon
/// anew (a tenth of ri3's instructions for such a frame among 10 windows). `tests/e2e/decorations.sh`.
struct Drawn {
    /// The layout they show, held so that no other layout can have its address.
    layout: Rc<Snapshot>,
    /// Where the output is and its scale.
    origin: (i32, i32, u64),
    look: Look,
    /// [`Icons::generation`].
    icons: u64,
    /// The pieces of each item of the output in `decos`, front to back.
    items: Vec<std::ops::Range<usize>>,
    decos: Vec<Deco>,
    /// The buffers of the pieces, kept from eviction while they are drawn this way.
    keys: Vec<DecoKey>,
}

/// What borders and titles look like besides the layout: the config's colors, font and title settings. Compared, not
/// invalidated: a reload brings no new layout, and nothing has to remember to say what changed.
struct Look {
    colors: Colors,
    font: Option<String>,
    title_align: TitleAlign,
    show_marks: bool,
}

impl Look {
    fn new(colors: &Colors, config: &Config) -> Self {
        Look { colors: *colors, font: config.font.clone(), title_align: config.title_align, show_marks: config.show_marks }
    }

    fn is(&self, colors: &Colors, config: &Config) -> bool {
        self.colors == *colors
            && self.font == config.font
            && self.title_align == config.title_align
            && self.show_marks == config.show_marks
    }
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
    /// The place of a window that has not drawn anything yet.
    Empty,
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
        if let Some(used) = &mut self.used {
            used.push(key);
        }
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
            // Those of kept borders and titles are in use, also where no rectangle was placed anew for a while.
            for key in self.drawn.values().flat_map(|drawn| &drawn.keys) {
                if let Some((_, last_used)) = self.buffers.get_mut(key) {
                    *last_used = self.frame;
                }
            }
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

/// The icon a titlebar or tab shows, where it has room for one, and its size in pixels on a monitor of `scale`.
pub fn title_icon(t: &Title, scale: f64) -> Option<(&TitleIcon, u32)> {
    let size = (t.rect.height - 2).max(0);
    let icon = t.icon.as_ref().filter(|i| size + 2 * i.padding < t.rect.width)?;
    Some((icon, (f64::from(size) * scale).round() as u32))
}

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
        let icon = title_icon(t, origin.scale).and_then(|(i, pixels)| {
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

    /// One side of a window's border.
    fn border(&mut self, item: &Item, output: ConId, origin: Origin, out: &mut Vec<Deco>) {
        let Item::Border { con, side, rect, role } = item else { return };
        let colors = self.colors.of(*role);
        let color = match side {
            Side::IndicatorRight | Side::IndicatorBottom => colors.indicator,
            _ => colors.child_border,
        };
        let key = DecoKey { output, con: *con, part: Part::Border(*side) };
        self.decorations.rect(key, *rect, color, origin, out);
    }

    /// The borders and titles of `shown`, to be kept for the frames after this one (see [`Drawn`]).
    fn place_decorations(
        &mut self,
        layout: &Rc<Snapshot>,
        shown: &OutputLayout,
        origin: Origin,
        place: (i32, i32, u64),
        icons: u64,
    ) -> Drawn {
        self.decorations.used = Some(Vec::new());
        let mut decos = Vec::new();
        let mut items = Vec::with_capacity(shown.items.len());
        for item in &shown.items {
            let start = decos.len();
            match item {
                Item::Window { .. } => {}
                Item::Border { .. } => self.border(item, shown.output, origin, &mut decos),
                Item::Title(title) => self.title(title, shown.output, origin, &mut decos),
            }
            items.push(start..decos.len());
        }
        let keys = self.decorations.used.take().unwrap_or_default();
        Drawn { layout: layout.clone(), origin: place, look: Look::new(self.colors, self.config), icons, items, decos, keys }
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

        // Borders and titles as the frame before had them where what they are made of is the same (the layout, the
        // output's place and scale, colors, font and icons), else placed anew. Kept only while every window has drawn
        // something: the places of those that have not (a fill, or nothing) change without a new layout.
        let all_drawn = self.windows.all_have_content();
        let place = (origin.x, origin.y, origin.scale.to_bits());
        let icons = self.icons.generation();
        let mut drawn = self.decorations.drawn.remove(&shown.output).filter(|drawn| {
            Rc::ptr_eq(&drawn.layout, &layout)
                && drawn.origin == place
                && drawn.icons == icons
                && drawn.look.is(self.colors, self.config)
        });
        if !all_drawn {
            drawn = None;
        } else if drawn.is_none() {
            drawn = Some(self.place_decorations(&layout, shown, origin, place, icons));
        }

        // Nobody knows yet how large these windows are.
        let unborn: Vec<ConId> = if all_drawn {
            Vec::new()
        } else {
            layout.windows.iter().filter(|p| self.windows.is_unborn(p)).map(|p| p.con).collect()
        };
        for (index, item) in shown.items.iter().enumerate() {
            if unborn.contains(&item.con()) {
                continue;
            }
            match (item, &drawn) {
                (Item::Window { window, rect, .. }, _) => {
                    if let Some(closed) = self.closing.get(*window) {
                        let at = origin.point(rect.x - closed.offset.x, rect.y - closed.offset.y);
                        let contents = closed.elements::<R>(at, origin.scale);
                        elements.extend(contents.into_iter().map(OutputElements::Closing));
                    } else if let Some(window_) = self.windows.get(*window) {
                        push_window(renderer, window_, *rect, origin, shown.fullscreen, self.release_shm, &mut elements);
                        // A new window that took longer than a layout waits for its first picture: what its app showed
                        // last time it drew, or i3's `client.background`, instead of nothing (black) until it comes.
                        if !self.windows.has_content(*window) {
                            let color = self.windows.app_background(window_).unwrap_or(self.colors.background);
                            let key = DecoKey { output: shown.output, con: item.con(), part: Part::Empty };
                            self.decorations.rect(key, *rect, color, origin, &mut decos);
                        }
                    }
                }
                (_, Some(drawn)) => {
                    for deco in &drawn.decos[drawn.items[index].clone()] {
                        push_deco(renderer, deco, &mut elements);
                    }
                }
                (Item::Border { .. }, None) => self.border(item, shown.output, origin, &mut decos),
                (Item::Title(title), None) => self.title(title, shown.output, origin, &mut decos),
            }
            push_decos(renderer, &mut decos, &mut elements);
        }
        if let Some(drawn) = drawn {
            let decorations = &mut *self.decorations;
            decorations.drawn.insert(shown.output, drawn);
            if decorations.drawn.len() > layout.outputs.len() {
                decorations.drawn.retain(|output, _| layout.outputs.iter().any(|o| o.output == *output));
            }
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
    // It may be smaller than its place because that is how it wants to be. If it has just not drawn that size yet (X11
    // windows always take what they are given), its contents stay where they were along an axis where an edge of its
    // place stayed, and the rest is filled with its background color meanwhile instead of stretching its edge pixels
    // (which turns text or scrollbars into stripes).
    let asked = window.toplevel().map(|t| t.with_committed_state(|state| state.and_then(|s| s.size)));
    let size = Size::from((rect.width, rect.height));
    let drawn = drawn_size(window);
    let pending = asked != Some(Some(size)) && drawn != size;
    let shift = if pending { content_shift(window, rect, drawn) } else { (0, 0) };
    if !pending && let Some(anchor) = window.user_data().get::<ContentAnchor>() {
        anchor.0.set(None);
    }
    let at = (rect.x + shift.0, rect.y + shift.1);
    let (location, scale) = (origin.point(at.0 - offset.x, at.1 - offset.y), origin.scale);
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
        // Only where its contents reach over the edge: on the other sides what a window draws around its geometry (GTK's
        // outline) stays, as it does once it has drawn its place.
        const FAR: i32 = 1 << 20;
        let (left, top) = (if at.0 < rect.x { rect.x } else { -FAR }, if at.1 < rect.y { rect.y } else { -FAR });
        let right = if at.0 + drawn.w > rect.x + rect.width { rect.x + rect.width } else { FAR };
        let bottom = if at.1 + drawn.h > rect.y + rect.height { rect.y + rect.height } else { FAR };
        let crop = Rectangle::from_extremities(origin.point(left, top), origin.point(right, bottom));
        let cut = surfaces.into_iter().filter_map(|s| CropRenderElement::from_element(s, scale, crop));
        elements.extend(cut.map(OutputElements::Cut));
    }
    if asked != Some(Some(size)) {
        // The part of its place its contents cover.
        let (x0, y0) = (at.0.max(rect.x), at.1.max(rect.y));
        let (x1, y1) = ((at.0 + drawn.w).min(rect.x + rect.width), (at.1 + drawn.h).min(rect.y + rect.height));
        let contents = origin.rect(Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)));
        let place = origin.rect(rect);
        push_background_fill(renderer, window, &surface, (origin.x, origin.y), location, scale, drawn, contents, place, elements);
    }
}

/// Where a window's contents were last shown at the size they have, while the window has not drawn the size of its
/// place yet, see [`content_moved`].
#[derive(Default)]
struct ContentAnchor(Cell<Option<Rect>>);

/// The layout shown moves `window` from `old` to `new`. If the window drew `old` and `new` has another size, its contents
/// stay where they are along an axis where an edge of its place stays, until it has drawn the new size, so that they
/// change once, when it has redrawn. A window that grows to the left or gets a tab bar above it would otherwise show its
/// contents moved over, and then back where they were (GTK's header bar, its close button) once it has redrawn. (X11
/// moves a window's pixels with its top left corner, unless the app asks for static gravity.)
pub fn content_moved(window: &Window, old: Rect, new: Rect) {
    window.user_data().insert_if_missing(ContentAnchor::default);
    let Some(anchor) = window.user_data().get::<ContentAnchor>() else { return };
    let drawn = drawn_size(window);
    if (old.width, old.height) == (new.width, new.height) || drawn == Size::from((new.width, new.height)) {
        // Moved as a whole, its contents with it, or it has drawn its new place already.
        anchor.0.set(None);
    } else if drawn == Size::from((old.width, old.height)) {
        anchor.0.set(Some(old));
    }
    // Otherwise it has not drawn its old place either: its contents are still where the anchor has them.
}

/// How far from the top left corner of `rect` a window that has not drawn that size shows its contents, see
/// [`content_moved`].
fn content_shift(window: &Window, rect: Rect, drawn: Size<i32, Logical>) -> (i32, i32) {
    let anchor = window.user_data().get::<ContentAnchor>().and_then(|a| a.0.get());
    let Some(old) = anchor.filter(|old| Size::from((old.width, old.height)) == drawn) else { return (0, 0) };
    let axis = |old_start: i32, old_len: i32, start: i32, len: i32| {
        if old_start != start && old_start + old_len == start + len { len - old_len } else { 0 }
    };
    (axis(old.x, old.width, rect.x, rect.width), axis(old.y, old.height, rect.y, rect.height))
}

/// The background color of a `wl_shm` buffer a surface committed, sampled before ri3 gave the buffer back
/// ([`note_background`]).
#[derive(Default)]
struct SampledBackground(Mutex<Sampled>);

/// A surface's sampled background color, and when it was sampled: a stream of pictures (a video, scrolling, an
/// animation) is sampled only now and then, as each sample reads 81 pixels of the client's memory, a twentieth of what
/// ri3 does for a picture of a video; a picture of which little changed since the sample not at all.
#[derive(Default, Clone, Copy)]
struct Sampled {
    color: Option<[f32; 4]>,
    /// The size of the picture it was sampled from.
    size: Option<Size<i32, Logical>>,
    sampled: Option<Instant>,
    committed: Option<Instant>,
    /// Commits of that size in a row so far, each soon after the one before.
    stream: u8,
    /// The commit of the last picture it saw, and how many of its buffer's pixels the commits since the sample
    /// changed (counted once for each commit that changed them).
    seen: Option<CommitCounter>,
    changed: u64,
}

impl Sampled {
    /// Pictures that come at least this often are a stream.
    const STREAM_GAP: Duration = Duration::from_millis(100);
    /// After this many of them, the stream is sampled at most every `STREAM_EVERY`: its color may be that old.
    const STREAM_AFTER: u8 = 4;
    const STREAM_EVERY: Duration = Duration::from_millis(500);

    /// Notes what the commit of a picture changed (`damage`, in buffer pixels) since the last one seen.
    fn saw(&mut self, commit: CommitCounter, damage: impl FnOnce(Option<CommitCounter>) -> u64) {
        if self.seen != Some(commit) {
            self.changed = self.changed.saturating_add(damage(self.seen));
            self.seen = Some(commit);
        }
    }

    /// Whether to sample the picture of `size` (`area` pixels in its buffer) a commit brings at `now`. A few pictures
    /// in a row are all sampled: the last of a change (a new theme) is the one that counts. Not one of which less than
    /// a tenth changed since the sample (a key typed, a blinking cursor, a clock): that keeps its background.
    fn wants(&mut self, size: Option<Size<i32, Logical>>, area: Option<u64>, now: Instant) -> bool {
        let streaming = self.color.is_some()
            && self.size == size
            && self.committed.is_some_and(|at| now.saturating_duration_since(at) < Self::STREAM_GAP);
        self.stream = if streaming { self.stream.saturating_add(1) } else { 0 };
        self.committed = Some(now);
        if self.color.is_some() && self.size == size && area.is_some_and(|area| self.changed.saturating_mul(10) < area) {
            return false;
        }
        self.stream < Self::STREAM_AFTER
            || self.sampled.is_none_or(|at| now.saturating_duration_since(at) >= Self::STREAM_EVERY)
    }

    /// `commit` is the commit of the picture sampled.
    fn sampled(&mut self, color: Option<[f32; 4]>, size: Option<Size<i32, Logical>>, commit: Option<CommitCounter>, now: Instant) {
        (self.color, self.size, self.sampled, self.committed) = (color, size, Some(now), Some(now));
        (self.seen, self.changed) = (commit, 0);
    }
}

/// Samples the background color of the `wl_shm` buffer `surface` just committed, while ri3 still holds it (it goes back
/// to the client at once, see [`crate::backend::release_shm`]): the fill of a window that has not drawn a larger size
/// yet takes it (see [`push_window`]). 81 pixels a commit, in a stream of pictures only now and then ([`Sampled`]).
/// Returns the color, if it sampled one.
pub fn note_background(surface: &WlSurface) -> Option<[f32; 4]> {
    let now = Instant::now();
    let (size, commit, wanted) = with_states(surface, |states| {
        let state = states.data_map.get::<RendererSurfaceStateUserData>().map(|data| data.lock().unwrap());
        let size = state.as_ref().and_then(|state| state.surface_size());
        let commit = state.as_ref().map(|state| state.current_commit());
        let Some(sampled) = states.data_map.get::<SampledBackground>() else { return (size, commit, true) };
        let mut sampled = sampled.0.lock().unwrap();
        let area = state.as_ref().and_then(|state| {
            let scale = u64::from(state.buffer_scale().max(1).unsigned_abs());
            state.buffer_size().map(|s| u64::from(s.w.max(0).unsigned_abs()) * u64::from(s.h.max(0).unsigned_abs()) * scale * scale)
        });
        if let (Some(state), Some(commit)) = (&state, commit) {
            sampled.saw(commit, |seen| {
                let pixels = |r: &Rectangle<i32, _>| u64::from(r.size.w.max(0).unsigned_abs()) * u64::from(r.size.h.max(0).unsigned_abs());
                state.damage_since(seen).iter().map(pixels).sum()
            });
        }
        (size, commit, sampled.wants(size, area, now))
    });
    if !wanted {
        return None;
    }
    let color = sample_shm_background(surface);
    with_states(surface, |states| {
        if color.is_some() {
            states.data_map.insert_if_missing_threadsafe(SampledBackground::default);
        }
        if let Some(sampled) = states.data_map.get::<SampledBackground>() {
            sampled.0.lock().unwrap().sampled(color, size, commit, now);
        }
    });
    color
}

fn sampled_background(surface: &WlSurface) -> Option<[f32; 4]> {
    with_states(surface, |states| states.data_map.get::<SampledBackground>()?.0.lock().unwrap().color)
}

/// Reusable solid-color buffers for filling uncovered space of a `wl_shm` window while it has not drawn a larger size
/// yet, one pair for every output it is on (by the output's position).
#[derive(Default)]
struct WindowFill(HashMap<(i32, i32), FillBuffers>);

#[derive(Default)]
struct FillBuffers([SolidColorBuffer; 4]);

/// Fills what `contents` (the part of a window that is drawn) leaves free of `place`, on any side. With the
/// background color sampled from its last `wl_shm` buffer (in CPU memory, while ri3 still held it); otherwise (GPU/dmabuf
/// textures) it stretches a single interior pixel of the renderer's copy, without any CPU↔GPU readback.
#[allow(clippy::too_many_arguments)]
fn push_background_fill<R>(
    renderer: &mut R,
    window: &Window,
    surface: &WlSurface,
    output: (i32, i32),
    location: Point<i32, Physical>,
    scale: f64,
    drawn: Size<i32, Logical>,
    contents: Rectangle<i32, Physical>,
    place: Rectangle<i32, Physical>,
    elements: &mut Vec<OutputElements<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    if contents.size.w <= 0 || contents.size.h <= 0 || contents.size == place.size {
        return;
    }
    let (c, p) = (contents, place);
    let (c_right, c_bottom, p_right, p_bottom) = (c.loc.x + c.size.w, c.loc.y + c.size.h, p.loc.x + p.size.w, p.loc.y + p.size.h);
    let strips: [Rectangle<i32, Physical>; 4] = [
        Rectangle::new(p.loc, (c.loc.x - p.loc.x, p.size.h).into()),
        Rectangle::new((c_right, p.loc.y).into(), (p_right - c_right, p.size.h).into()),
        Rectangle::new((c.loc.x, p.loc.y).into(), (c.size.w, c.loc.y - p.loc.y).into()),
        Rectangle::new((c.loc.x, c_bottom).into(), (c.size.w, p_bottom - c_bottom).into()),
    ];
    let content = content_surface(surface, window.geometry().loc, drawn);
    if let Some(color) = sample_shm_background(&content).or_else(|| sampled_background(&content)) {
        window.user_data().insert_if_missing(|| RefCell::new(WindowFill::default()));
        let mut fills = window.user_data().get::<RefCell<WindowFill>>().expect("just inserted").borrow_mut();
        let fill = fills.0.entry(output).or_default();
        for (strip, buffer) in strips.iter().zip(&mut fill.0) {
            if strip.size.w <= 0 || strip.size.h <= 0 {
                continue;
            }
            buffer.update((strip.size.w, strip.size.h), color);
            let element = SolidColorRenderElement::from_buffer(buffer, strip.loc, Scale::from(1.0), 1.0, Kind::Unspecified);
            elements.push(OutputElements::Solid(element));
        }
        return;
    }

    // Non-SHM (GPU/dmabuf) texture: enlarge a single pixel on the GPU without any readback stall. One just inside the
    // bottom left corner, which terminals, toolkits and pages mostly leave to their background: away from scroll bars on
    // the right and toolbars at the top, below the text of a terminal's last row, which a pixel in the middle of a
    // window would hit (and change color as the text changes).
    let inset = 2 + scale.ceil() as i32;
    let sample_at = Point::from((c.loc.x + inset.min(c.size.w - 1), c.loc.y + (c.size.h - 1 - inset).max(0)));
    let pixel = Rectangle::new(sample_at, (1, 1).into());
    for strip in strips.iter().filter(|strip| strip.size.w > 0 && strip.size.h > 0) {
        let surfaces: Vec<WaylandSurfaceRenderElement<R>> =
            render_elements_from_surface_tree(renderer, surface, location, scale, 1.0, Kind::Unspecified);
        let on_top = surfaces.into_iter().find(|s| s.geometry(scale.into()).contains(sample_at));
        let Some(dot) = on_top.and_then(|s| CropRenderElement::from_element(s, scale, pixel)) else { return };
        let relocated = RelocateRenderElement::from_element(dot, strip.loc - sample_at, Relocate::Relative);
        let stretch = (f64::from(strip.size.w), f64::from(strip.size.h));
        elements.push(OutputElements::Stretched(RescaleRenderElement::from_element(relocated, strip.loc, stretch)));
    }
}

/// Topmost surface in the tree that covers the center of `window` (handles apps that paint their body in a subsurface).
fn content_surface(root: &WlSurface, offset: Point<i32, Logical>, drawn: Size<i32, Logical>) -> WlSurface {
    let center = Point::from((offset.x + drawn.w / 2, offset.y + drawn.h / 2));
    let mut found = None;
    with_surface_tree_downward(
        root,
        Point::<i32, Logical>::default(),
        |_, states, parent| {
            let view = states.data_map.get::<RendererSurfaceStateUserData>().and_then(|d| d.lock().unwrap().view());
            view.map_or(TraversalAction::SkipChildren, |v| TraversalAction::DoChildren(*parent + v.offset))
        },
        |surface, states, parent| {
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else { return };
            let state = data.lock().unwrap();
            let Some(view) = state.view() else { return };
            if state.buffer().is_none() {
                return;
            }
            let rect = Rectangle::new(*parent + view.offset, view.dst);
            if rect.contains(center) {
                found = Some(surface.clone());
            }
        },
        |_, _, _| true,
    );
    found.unwrap_or_else(|| root.clone())
}

/// Samples a grid of interior pixels directly from a `wl_shm` buffer (no GPU readback, < 1 µs), while ri3 still holds
/// it. One that went back to the client ([`crate::backend::release_shm`]) is the client's to draw the next picture into
/// (or to free): the fill then takes a pixel of ri3's copy, as for GPU buffers.
fn sample_shm_background(surface: &WlSurface) -> Option<[f32; 4]> {
    let (buffer, shown) = with_renderer_surface_state(surface, |state| {
        // The part of the buffer the window shows (a viewport may crop it), in its pixels, unless it is rotated.
        let scale = f64::from(state.buffer_scale());
        let shown = state.view().filter(|_| state.buffer_transform() == Transform::Normal).map(|view| {
            let src = view.src;
            let (x, y) = ((src.loc.x * scale).round() as i64, (src.loc.y * scale).round() as i64);
            (x, y, (src.size.w * scale).round() as i64, (src.size.h * scale).round() as i64)
        });
        let buffer = state.buffer().filter(|buffer| !buffer.is_released())?;
        Some((buffer.clone(), shown))
    })
    .flatten()?;
    with_buffer_contents(&buffer, |ptr, len, spec| {
        let format = match spec.format {
            wl_shm::Format::Argb8888 => PixelOrder::Bgra,
            wl_shm::Format::Xrgb8888 => PixelOrder::Bgrx,
            wl_shm::Format::Abgr8888 => PixelOrder::Rgba,
            wl_shm::Format::Xbgr8888 => PixelOrder::Rgbx,
            _ => return None,
        };
        if spec.offset < 0 || spec.width <= 0 || spec.height <= 0 || spec.stride < spec.width * 4 {
            return None;
        }
        let (offset, w, h, stride) = (spec.offset as usize, spec.width as usize, spec.height as usize, spec.stride as usize);
        let needed = offset.checked_add(h.checked_mul(stride)?)?;
        if needed > len {
            return None;
        }
        // Safety: `with_buffer_contents` guards against SIGBUS and `needed <= len`.
        let bytes = unsafe { std::slice::from_raw_parts(ptr.add(offset), h * stride) };
        let (x, y, w, h) = match shown {
            Some((x, y, sw, sh)) => {
                let (x, y) = (x.clamp(0, w as i64 - 1) as usize, y.clamp(0, h as i64 - 1) as usize);
                (x, y, (sw.max(1) as usize).min(w - x), (sh.max(1) as usize).min(h - y))
            }
            None => (0, 0, w, h),
        };
        sample_grid(&bytes[y * stride + x * 4..], w, h, stride, format)
    })
    .ok()
    .flatten()
}

#[derive(Clone, Copy)]
enum PixelOrder {
    Bgra,
    Bgrx,
    Rgba,
    Rgbx,
}

/// Samples a 9×9 grid from the window's interior (skipping menubars at the top and scrollbars on the right) and picks
/// the dominant color.
fn sample_grid(bytes: &[u8], w: usize, h: usize, stride: usize, order: PixelOrder) -> Option<[f32; 4]> {
    const GRID: usize = 9;
    let (x0, x1) = if w >= 16 { (w * 10 / 100, w * 85 / 100) } else { (0, w) };
    let (y0, y1) = if h >= 16 { (h * 15 / 100, h * 90 / 100) } else { (0, h) };
    let (span_x, span_y) = ((x1 - x0).max(1), (y1 - y0).max(1));
    let mut samples = Vec::with_capacity(GRID * GRID);
    for gy in 0..GRID {
        let y = (y0 + (gy * 2 + 1) * span_y / (GRID * 2)).min(h - 1);
        for gx in 0..GRID {
            let x = (x0 + (gx * 2 + 1) * span_x / (GRID * 2)).min(w - 1);
            let at = y * stride + x * 4;
            let p = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
            let rgba = match order {
                PixelOrder::Bgra => [p[2], p[1], p[0], p[3]],
                PixelOrder::Bgrx => [p[2], p[1], p[0], 255],
                PixelOrder::Rgba => p,
                PixelOrder::Rgbx => [p[0], p[1], p[2], 255],
            };
            samples.push(rgba);
        }
    }
    dominant_color(&samples)
}

/// The most frequent non-transparent color in `samples`, or the average of the most frequent coarse bucket if every
/// sample differs (e.g. a gradient or photo). Of several as frequent, the one that came first last.
fn dominant_color(samples: &[[u8; 4]]) -> Option<[f32; 4]> {
    let mut counts: Vec<([u8; 4], u16)> = Vec::with_capacity(samples.len());
    let mut found = Finder::default();
    for &c in samples {
        if c[3] == 0 {
            continue;
        }
        match found.find(&counts, c, |(k, _)| *k == c) {
            Ok(i) => counts[i].1 += 1,
            Err(slot) => {
                counts.push((c, 1));
                found.added(&counts, slot, |(k, _)| *k);
            }
        }
    }
    let &(best, max) = counts.iter().max_by_key(|(_, n)| *n)?;
    let chosen = if max >= 2 {
        best
    } else {
        let mut buckets: Vec<([u8; 4], [u32; 4], u32)> = Vec::with_capacity(counts.len());
        let mut found = Finder::default();
        for &(c, _) in &counts {
            let key = c.map(|v| v >> 4);
            match found.find(&buckets, key, |(k, _, _)| *k == key) {
                Ok(i) => {
                    let (_, sum, n) = &mut buckets[i];
                    for i in 0..4 {
                        sum[i] += u32::from(c[i]);
                    }
                    *n += 1;
                }
                Err(slot) => {
                    buckets.push((key, c.map(u32::from), 1));
                    found.added(&buckets, slot, |(k, _, _)| *k);
                }
            }
        }
        let &(_, sum, n) = buckets.iter().max_by_key(|(_, _, n)| *n)?;
        sum.map(|v| (v / n) as u8)
    };
    Some(chosen.map(|v| f32::from(v) / 255.0))
}

/// Finds an entry of a list by its color key for [`dominant_color`]: by walking the list while it is short, through a
/// table on the stack once it has more entries (a frame of a video has 81 different colors: 3240 comparisons walking).
#[derive(Default)]
struct Finder {
    /// Index + 1 of the entry in each slot, 0 for none; `None` while the list is short.
    slots: Option<[u8; 256]>,
}

impl Finder {
    /// Entries walked before the table is used; at most as many as the table takes at half full.
    const WALKED: usize = 16;
    const MOST: usize = 128;

    fn slot(key: [u8; 4]) -> usize {
        (u32::from_ne_bytes(key).wrapping_mul(0x9e37_79b9) >> 24) as usize
    }

    /// The index of the entry `is` confirms, or (with the table) the free slot for `key`.
    fn find<T>(&self, list: &[T], key: [u8; 4], is: impl Fn(&T) -> bool) -> Result<usize, usize> {
        let Some(slots) = &self.slots else { return list.iter().position(is).ok_or(usize::MAX) };
        let mut slot = Self::slot(key);
        loop {
            match slots[slot] {
                0 => return Err(slot),
                index if is(&list[usize::from(index) - 1]) => return Ok(usize::from(index) - 1),
                _ => slot = (slot + 1) & 255,
            }
        }
    }

    /// The last entry of `list` was added (in `slot`, if the table found it free).
    fn added<T>(&mut self, list: &[T], slot: usize, key: impl Fn(&T) -> [u8; 4]) {
        match &mut self.slots {
            Some(slots) if list.len() <= Self::MOST => slots[slot] = list.len() as u8,
            // Too many for the table: walking again, as for few.
            Some(_) => self.slots = None,
            None if list.len() == Self::WALKED => {
                let mut slots = [0; 256];
                for (i, entry) in list.iter().enumerate() {
                    let mut slot = Self::slot(key(entry));
                    while slots[slot] != 0 {
                        slot = (slot + 1) & 255;
                    }
                    slots[slot] = i as u8 + 1;
                }
                self.slots = Some(slots);
            }
            None => {}
        }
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
            text => push_deco(renderer, &text, elements),
        }
    }
}

/// A decoration piece, as an element of the renderer.
fn push_deco<R>(renderer: &mut R, deco: &Deco, elements: &mut Vec<OutputElements<R>>)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    match deco {
        Deco::Solid(e) => elements.push(OutputElements::Solid(e.clone())),
        Deco::Text(text, loc, size) => {
            // The whole buffer (physical pixels) drawn over the logical size.
            let src = Rectangle::from_size((text.size.0 as f64, text.size.1 as f64).into());
            let element = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                loc.to_f64(),
                &text.buffer,
                None,
                Some(src),
                Some((*size).into()),
                Kind::Unspecified,
            );
            match element {
                Ok(e) => elements.push(OutputElements::Text(e)),
                Err(err) => tracing::warn!(?err, "failed to upload title text"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Commits of a picture of `size` at these milliseconds: which of them `Sampled` samples.
    fn samples(sampled: &mut Sampled, start: Instant, size: (i32, i32), at: impl IntoIterator<Item = u64>) -> Vec<u64> {
        let size = Some(Size::from(size));
        let mut taken = Vec::new();
        for ms in at {
            let now = start + Duration::from_millis(ms);
            if sampled.wants(size, None, now) {
                sampled.sampled(Some([1.0; 4]), size, None, now);
                taken.push(ms);
            }
        }
        taken
    }

    /// A commit at `ms` of a picture of `size` that changed `pixels` of it: whether `Sampled` samples it.
    fn commit(sampled: &mut Sampled, counter: &mut CommitCounter, start: Instant, ms: u64, size: (i32, i32), pixels: u64) -> bool {
        counter.increment();
        let now = start + Duration::from_millis(ms);
        let (area, size) = (u64::from((size.0 * size.1).unsigned_abs()), Some(Size::from(size)));
        sampled.saw(*counter, |_| pixels);
        let wanted = sampled.wants(size, Some(area), now);
        if wanted {
            sampled.sampled(Some([1.0; 4]), size, Some(*counter), now);
        }
        wanted
    }

    #[test]
    fn a_picture_of_which_little_changed_since_the_sample_is_not_sampled() {
        let (mut sampled, mut counter, start) = (Sampled::default(), CommitCounter::default(), Instant::now());
        let mut at = |ms, size, pixels| commit(&mut sampled, &mut counter, start, ms, size, pixels);
        assert!(at(0, (300, 200), 60_000), "the first picture");
        // Typing: each key changes 200 of its 60 000 pixels, a key every 150 ms (no stream).
        let keys: Vec<bool> = (1..30).map(|i| at(i * 150, (300, 200), 200)).collect();
        assert_eq!(keys.iter().filter(|&&s| s).count(), 0, "keys that changed less than a tenth in all");
        assert!(at(30 * 150, (300, 200), 200), "a tenth of the picture changed since the sample");
        assert!(!at(31 * 150, (300, 200), 200), "and counted anew from there");
        assert!(at(32 * 150, (300, 200), 60_000), "a picture drawn anew");
        assert!(at(33 * 150, (400, 200), 200), "another size");
    }

    #[test]
    fn a_stream_of_pictures_is_sampled_now_and_then() {
        let (mut sampled, start) = (Sampled::default(), Instant::now());
        // A video at 30 pictures a second: its first four, then one every half second.
        let video = samples(&mut sampled, start, (640, 360), (0..40).map(|i| i * 33));
        assert_eq!(video, [0, 33, 66, 99, 627, 1155]);
        // After a pause the next picture counts, and the few after it.
        assert_eq!(samples(&mut sampled, start, (640, 360), [1500, 1550, 1600]), [1500, 1550, 1600]);
        // As does a picture of another size.
        let mut stream = Sampled::default();
        samples(&mut stream, start, (640, 360), (0..10).map(|i| i * 16));
        assert_eq!(samples(&mut stream, start, (800, 600), [160, 176]), [160, 176]);
    }

    #[test]
    fn a_few_pictures_in_a_row_are_all_sampled() {
        // A change that takes a few pictures (a new theme): the last one is what stays.
        let (mut sampled, start) = (Sampled::default(), Instant::now());
        assert_eq!(samples(&mut sampled, start, (300, 200), [0, 10, 20, 30]), [0, 10, 20, 30]);
        // Typing: a picture for each key.
        assert_eq!(samples(&mut sampled, start, (300, 200), (1..10).map(|i| 1000 + i * 120)).len(), 9);
    }

    #[test]
    fn a_stream_without_a_color_is_sampled_until_it_has_one() {
        let (mut sampled, start) = (Sampled::default(), Instant::now());
        let size = Some(Size::from((10, 10)));
        for ms in (0..20).map(|i| i * 10) {
            let now = start + Duration::from_millis(ms);
            assert!(sampled.wants(size, Some(100), now), "at {ms} ms");
            sampled.sampled(None, size, None, now);
        }
    }

    fn rgba_approx(got: [f32; 4], want: [u8; 4]) {
        for (g, w) in got.into_iter().zip(want) {
            assert!((g - f32::from(w) / 255.0).abs() < 1e-4, "got {got:?}, want {want:?}");
        }
    }

    #[test]
    fn sample_grid_ignores_menubar_and_scrollbar() {
        let (w, h) = (100usize, 100usize);
        let bg = [0x2a, 0x3a, 0x1d, 0xff]; // BGRX for #1d3a2a
        let chrome = [0x88, 0x88, 0x88, 0xff];
        let text = [0xdd, 0xdd, 0xdd, 0xff];
        let mut buf = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let pixel = if y < 12 || x >= 88 {
                    chrome
                } else if (x + y) % 7 == 0 {
                    text
                } else {
                    bg
                };
                buf[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&pixel);
            }
        }
        let color = sample_grid(&buf, w, h, w * 4, PixelOrder::Bgrx).unwrap();
        rgba_approx(color, [0x1d, 0x3a, 0x2a, 0xff]);
    }

    /// What [`dominant_color`] did before it had a table: the same answer for any samples.
    fn dominant_color_by_walking(samples: &[[u8; 4]]) -> Option<[f32; 4]> {
        let mut counts: Vec<([u8; 4], u16)> = Vec::new();
        for &c in samples {
            if c[3] == 0 {
                continue;
            }
            if let Some((_, n)) = counts.iter_mut().find(|(k, _)| *k == c) {
                *n += 1;
            } else {
                counts.push((c, 1));
            }
        }
        let &(best, max) = counts.iter().max_by_key(|(_, n)| *n)?;
        let chosen = if max >= 2 {
            best
        } else {
            let mut buckets: Vec<([u8; 4], [u32; 4], u32)> = Vec::new();
            for &(c, _) in &counts {
                let key = c.map(|v| v >> 4);
                if let Some((_, sum, n)) = buckets.iter_mut().find(|(k, _, _)| *k == key) {
                    for i in 0..4 {
                        sum[i] += u32::from(c[i]);
                    }
                    *n += 1;
                } else {
                    buckets.push((key, c.map(u32::from), 1));
                }
            }
            let &(_, sum, n) = buckets.iter().max_by_key(|(_, _, n)| *n)?;
            sum.map(|v| (v / n) as u8)
        };
        Some(chosen.map(|v| f32::from(v) / 255.0))
    }

    #[test]
    fn dominant_color_answers_as_walking_all_colors_did() {
        // A small xorshift, so that the samples are the same at every run: few colors (ties), many (all different,
        // buckets), some transparent, and the 81 of a frame.
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..3000 {
            let len = [0, 1, 2, 5, 16, 17, 81, 300][round % 8];
            let palette = [1u64, 2, 3, 8, 40, 256][(round / 8) % 6];
            let samples: Vec<[u8; 4]> = (0..len)
                .map(|_| {
                    let v = next() % palette * 0x0101_0103 + next() % 2;
                    let alpha = if next() % 9 == 0 { 0 } else { 255 };
                    [(v >> 3) as u8, (v >> 9) as u8, (v >> 17) as u8, alpha]
                })
                .collect();
            assert_eq!(dominant_color(&samples), dominant_color_by_walking(&samples), "{samples:?}");
        }
    }

    #[test]
    fn dominant_color_skips_transparent_and_handles_gradients() {
        assert_eq!(dominant_color(&[[10, 20, 30, 0], [40, 50, 60, 0]]), None);
        let gradient: Vec<[u8; 4]> = (0..16u8).map(|i| [0x20 + i, 0x30 + i / 2, 0x40, 0xff]).collect();
        let color = dominant_color(&gradient).unwrap();
        assert!(color[0] > 0.1 && color[0] < 0.25 && color[3] == 1.0, "{color:?}");
    }
}
