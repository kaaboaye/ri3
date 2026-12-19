//! Integer rectangles in logical pixels.

use std::ops::{Add, Sub};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect { x, y, width, height }
    }

    /// At least one pixel wide and high (i3's `rect_sanitize_dimensions`). A Wayland window asked to be zero wide
    /// would choose its own width.
    pub fn sanitize(self) -> Rect {
        Rect::new(self.x, self.y, self.width.max(1), self.height.max(1))
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }

    pub fn center(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    pub fn to_ipc(self) -> ri3_ipc::reply::Rect {
        ri3_ipc::reply::Rect { x: self.x, y: self.y, width: self.width, height: self.height }
    }
}

/// Adds every field (i3's `rect_add`, used with relative insets).
impl Add for Rect {
    type Output = Rect;

    fn add(self, other: Rect) -> Rect {
        Rect::new(self.x + other.x, self.y + other.y, self.width + other.width, self.height + other.height)
    }
}

/// Subtracts every field (i3's `rect_sub`).
impl Sub for Rect {
    type Output = Rect;

    fn sub(self, other: Rect) -> Rect {
        Rect::new(self.x - other.x, self.y - other.y, self.width - other.width, self.height - other.height)
    }
}
