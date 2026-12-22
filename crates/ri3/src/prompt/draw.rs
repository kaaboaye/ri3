//! Drawing for questions on the screen: text and rectangles in absolute logical coordinates, sharp at every scale.

use std::collections::HashMap;

use ri3_tree::Rect;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::utils::Scale;

use crate::render::{Deco, Origin, OutputElements, push_decos};
use crate::text::{Text, TextBuffer};

pub const DIM: [f32; 4] = [0.0, 0.0, 0.0, 0.5];
pub const PANEL: [f32; 4] = [0.133, 0.133, 0.133, 1.0];
pub const BORDER: [f32; 4] = [0.298, 0.471, 0.6, 1.0];
pub const SELECTED_ROW: [f32; 4] = [0.157, 0.333, 0.467, 1.0];
pub const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
pub const GREY: [f32; 4] = [0.6, 0.6, 0.6, 1.0];
pub const BADGE_FONT: &str = "pango:monospace bold 12";

/// Color buffers kept between frames, by output and order, so only what changed is drawn again.
#[derive(Default)]
pub struct Solids(HashMap<(String, u32), SolidColorBuffer>);

/// What a question shows on one output. Pieces are added front to back; within a layer, text is in front of rectangles.
pub struct Canvas<'a> {
    pub name: String,
    /// The output's place.
    pub output: Rect,
    pub origin: Origin,
    /// The config's font.
    pub font: Option<&'a str>,
    text: &'a mut Text,
    solids: &'a mut Solids,
    next_solid: u32,
    layers: Vec<Layer>,
}

#[derive(Default)]
struct Layer {
    texts: Vec<(TextBuffer, Rect)>,
    solids: Vec<SolidColorRenderElement>,
}

impl<'a> Canvas<'a> {
    pub fn new(
        name: String,
        output: Rect,
        origin: Origin,
        font: Option<&'a str>,
        text: &'a mut Text,
        solids: &'a mut Solids,
    ) -> Canvas<'a> {
        Canvas { name, output, origin, font, text, solids, next_solid: 0, layers: vec![Layer::default()] }
    }

    /// What follows is behind everything so far.
    pub fn behind(&mut self) {
        self.layers.push(Layer::default());
    }

    pub fn line_height(&self) -> i32 {
        self.text.font_height(self.font)
    }

    pub fn badge_height(&self) -> i32 {
        self.text.font_height(Some(BADGE_FONT))
    }

    pub fn text_width(&self, string: &str) -> i32 {
        self.text.width(string, self.font)
    }

    /// Text in the config's font, centred vertically and cut off at the end if it is too long.
    pub fn text(&mut self, string: &str, color: [f32; 4], at: Rect) {
        self.text_in(string, self.font, color, at);
    }

    pub fn badge(&mut self, string: &str, color: [f32; 4], at: Rect) {
        self.text_in(string, Some(BADGE_FONT), color, at);
    }

    fn text_in(&mut self, string: &str, font: Option<&str>, color: [f32; 4], at: Rect) {
        if let Some((buffer, width)) = self.text.render(string, font, color, at.width, at.height, self.origin.scale) {
            self.layer().texts.push((buffer, Rect::new(at.x, at.y, width, at.height)));
        }
    }

    pub fn picture(&mut self, picture: TextBuffer, at: Rect) {
        self.layer().texts.push((picture, at));
    }

    pub fn fill(&mut self, r: Rect, color: [f32; 4]) {
        if r.width <= 0 || r.height <= 0 {
            return;
        }
        let physical = self.origin.rect(r);
        let size = (physical.size.w, physical.size.h);
        let key = (self.name.clone(), self.next_solid);
        self.next_solid += 1;
        let buffer = self.solids.0.entry(key).or_insert_with(|| SolidColorBuffer::new(size, color));
        buffer.update(size, color);
        let element = SolidColorRenderElement::from_buffer(buffer, physical.loc, Scale::from(1.0), 1.0, Kind::Unspecified);
        self.layer().solids.push(element);
    }

    /// The edges of a rectangle, inside it.
    pub fn outline(&mut self, r: Rect, width: i32, color: [f32; 4]) {
        for edge in [
            Rect::new(r.x, r.y, r.width, width),
            Rect::new(r.x, r.y + r.height - width, r.width, width),
            Rect::new(r.x, r.y + width, width, r.height - 2 * width),
            Rect::new(r.x + r.width - width, r.y + width, width, r.height - 2 * width),
        ] {
            self.fill(edge, color);
        }
    }

    /// A box for text and rows, which have to be drawn before it.
    pub fn panel(&mut self, r: Rect) {
        self.fill(r, PANEL);
        self.fill(Rect::new(r.x - 2, r.y - 2, r.width + 4, r.height + 4), BORDER);
    }

    fn layer(&mut self) -> &mut Layer {
        self.layers.last_mut().expect("never empty")
    }

    pub fn elements<R>(self, renderer: &mut R) -> Vec<OutputElements<R>>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Send + Clone + Texture + 'static,
    {
        let origin = self.origin;
        let mut elements = Vec::new();
        for layer in self.layers {
            let texts = layer.texts.into_iter();
            let texts = texts.map(|(buffer, at)| Deco::Text(buffer, origin.point(at.x, at.y), (at.width, at.height)));
            push_decos(renderer, &mut texts.chain(layer.solids.into_iter().map(Deco::Solid)).collect(), &mut elements);
        }
        elements
    }
}

/// Where a click lands: the first of `targets` (front to back) at this position.
pub fn hit<T: Copy>(targets: &[(Rect, T)], at: smithay::utils::Point<f64, smithay::utils::Logical>) -> Option<T> {
    let (x, y) = (at.x.floor() as i32, at.y.floor() as i32);
    let inside = |r: &Rect| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
    targets.iter().find(|(r, _)| inside(r)).map(|(_, target)| *target)
}
