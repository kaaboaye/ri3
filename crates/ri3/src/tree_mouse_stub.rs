//! TEMPORARY stand-in for ri3_tree::mouse until it lands.
#![allow(dead_code, unused_variables)]
use ri3_tree::con::Orientation;
use ri3_tree::{ConId, Rect, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickDest { Border, Decoration, Inside }
#[derive(Debug, Clone, Copy)]
pub struct Click { pub con: ConId, pub dest: ClickDest }
pub struct ClickInput { pub button: u32, pub release: bool, pub mod_pressed: bool, pub shift: bool }
pub struct BindingScope { pub border: bool, pub whole_window: bool, pub exclude_titlebar: bool }
#[derive(Debug, Clone, Copy)]
pub enum Corner { TopLeft, TopRight, BottomLeft, BottomRight }
#[derive(Debug, Clone)]
pub struct Drop { pub indicator: Option<Rect> }
pub enum ClickOutcome {
    RunBinding,
    PassThrough,
    Consume,
    FloatingMove { floating_con: ConId, use_threshold: bool },
    FloatingResize { floating_con: ConId, corner: Corner, proportional: bool },
    TilingResize { first: ConId, second: ConId, orientation: Orientation, initial_position: i32, use_threshold: bool },
    TilingDrag { con: ConId, use_threshold: bool },
}
pub trait TreeMouse {
    fn click_at(&self, x: i32, y: i32) -> Option<Click> { None }
    fn route_click(&mut self, click: Click, input: &ClickInput, binding: Option<BindingScope>, x: i32, y: i32) -> ClickOutcome { ClickOutcome::PassThrough }
    fn click_on_root(&mut self, x: i32, y: i32) {}
    fn drop_target(&self, dragged: ConId, x: i32, y: i32) -> Option<Drop> { None }
    fn apply_drop(&mut self, dragged: ConId, drop: &Drop, swap: bool) {}
    fn floating_drag_to(&mut self, fc: ConId, start: Rect, dx: i32, dy: i32) {}
    fn floating_resize_drag(&mut self, fc: ConId, start: Rect, corner: Corner, dx: i32, dy: i32, proportional: bool) {}
    fn floating_revert(&mut self, fc: ConId, start: Rect) {}
    fn tiling_resize_clamp(&self, first: ConId, orientation: Orientation, position: i32) -> Option<i32> { None }
    fn tiling_resize_finish(&mut self, first: ConId, second: ConId, pixels: i32) -> bool { false }
    fn focus_follows_mouse(&mut self, x: i32, y: i32) -> bool { false }
    fn hover_target(&self, x: i32, y: i32) -> Option<ConId> { None }
}
impl TreeMouse for Tree {}
