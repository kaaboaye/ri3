//! Windows that are gone while the layout on screen still has them.
//!
//! When a window closes, the others are asked to fill its place, and until they have drawn that, the old layout
//! stays (see [`crate::layout`]). The closed window's surface is empty by then, so its last contents are kept
//! here: the textures the renderer already has, without copying any pixels.

use std::any::Any;
use std::collections::HashMap;

use ri3_tree::WindowId;
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::{Id, Kind};
use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, SurfaceView};
use smithay::backend::renderer::{ContextId, Renderer, Texture};
use smithay::desktop::Window;
use smithay::utils::{Logical, Physical, Point, Transform};
use smithay::wayland::compositor::{TraversalAction, with_surface_tree_downward};
use smithay::wayland::seat::WaylandFocus;

/// The last contents of closed windows, by window.
#[derive(Default)]
pub struct ClosingWindows {
    windows: HashMap<WindowId, ClosingWindow>,
}

pub struct ClosingWindow {
    /// The window's geometry offset (the size of client-side shadows).
    pub offset: Point<i32, Logical>,
    /// `Contents<T>` with the texture type of the renderer it was taken from.
    contents: Box<dyn Any>,
}

struct Contents<T: Texture> {
    context: ContextId<T>,
    /// Front to back.
    surfaces: Vec<SurfaceContents<T>>,
}

struct SurfaceContents<T> {
    id: Id,
    texture: T,
    offset: Point<f64, Logical>,
    view: SurfaceView,
    scale: i32,
    transform: Transform,
}

impl ClosingWindows {
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn insert(&mut self, id: WindowId, window: ClosingWindow) {
        self.windows.insert(id, window);
    }

    pub fn get(&self, id: WindowId) -> Option<&ClosingWindow> {
        self.windows.get(&id)
    }

    pub fn remove(&mut self, id: WindowId) {
        self.windows.remove(&id);
    }

    /// Forgets the windows that are not on screen anymore.
    pub fn retain(&mut self, on_screen: impl Fn(WindowId) -> bool) {
        self.windows.retain(|id, _| on_screen(*id));
    }
}

impl ClosingWindow {
    /// What `renderer` last drew for `window`. Call it before the window's surface is destroyed.
    pub fn take<R>(renderer: &R, window: &Window) -> Option<ClosingWindow>
    where
        R: Renderer,
        R::TextureId: Texture + Clone + 'static,
    {
        Self::take_with(renderer, window, |texture| Some(texture.clone()))
    }

    /// Like [`ClosingWindow::take`], transforming each surface texture with `detach` so it no longer shares
    /// mutable state cleared when the surface is destroyed (e.g. `MultiTexture` in `surface.data_map`).
    pub fn take_with<R>(
        renderer: &R,
        window: &Window,
        detach: impl Fn(&R::TextureId) -> Option<R::TextureId>,
    ) -> Option<ClosingWindow>
    where
        R: Renderer,
        R::TextureId: Texture + Clone + 'static,
    {
        let surface = window.wl_surface()?;
        let context = renderer.context_id();
        let mut surfaces = Vec::new();
        with_surface_tree_downward(
            &surface,
            Point::<f64, Logical>::default(),
            |_, states, parent| {
                let view = states.data_map.get::<RendererSurfaceStateUserData>().and_then(|d| d.lock().unwrap().view());
                view.map_or(TraversalAction::SkipChildren, |v| TraversalAction::DoChildren(*parent + v.offset.to_f64()))
            },
            |_, states, parent| {
                let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else { return };
                let state = data.lock().unwrap();
                if let (Some(view), Some(texture)) = (state.view(), state.texture(context.clone()))
                    && let Some(texture) = detach(texture)
                {
                    surfaces.push(SurfaceContents {
                        id: Id::new(),
                        texture,
                        offset: *parent + view.offset.to_f64(),
                        view,
                        scale: state.buffer_scale(),
                        transform: state.buffer_transform(),
                    });
                }
            },
            |_, _, _| true,
        );
        let contents = Box::new(Contents { context, surfaces });
        Some(ClosingWindow { offset: window.geometry().loc, contents })
    }

    /// Elements that draw the window at `location`, front to back.
    pub fn elements<R>(&self, location: Point<i32, Physical>, scale: f64) -> Vec<TextureRenderElement<R::TextureId>>
    where
        R: Renderer,
        R::TextureId: Texture + Clone + 'static,
    {
        let Some(contents) = self.contents.downcast_ref::<Contents<R::TextureId>>() else { return Vec::new() };
        let surfaces = contents.surfaces.iter();
        surfaces
            .map(|s| {
                TextureRenderElement::from_static_texture(
                    s.id.clone(),
                    contents.context.clone(),
                    location.to_f64() + s.offset.to_physical(scale),
                    s.texture.clone(),
                    s.scale,
                    s.transform,
                    None,
                    Some(s.view.src),
                    Some(s.view.dst),
                    None,
                    Kind::Unspecified,
                )
            })
            .collect()
    }
}
