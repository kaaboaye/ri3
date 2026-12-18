//! Pointer barriers on external monitor edges for `org.freedesktop.impl.portal.InputCapture`.
//!
//! Pure geometry with unit tests: validates barriers against the active output zones according to the freedesktop
//! InputCapture specification (must lie on a single zone's external edge, horizontal or vertical, non-zero id, and not
//! border another zone), and detects when a relative pointer motion crosses an armed barrier toward the outside.

use std::collections::HashSet;

use smithay::utils::{Logical, Point};

/// The most barriers a session may have, and so the most one `SetPointerBarriers` call may carry.
pub const MAX_BARRIERS: usize = 64;

/// One monitor zone as `GetZones` reports it: `(width, height, x, y)` in logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Zone {
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
}

impl Zone {
    pub fn right(self) -> i32 {
        self.x + self.width as i32
    }

    pub fn bottom(self) -> i32 {
        self.y + self.height as i32
    }

    pub fn to_tuple(self) -> (u32, u32, i32, i32) {
        (self.width, self.height, self.x, self.y)
    }

    pub fn contains_point(self, p: Point<f64, Logical>) -> bool {
        p.x >= f64::from(self.x)
            && p.x < f64::from(self.right())
            && p.y >= f64::from(self.y)
            && p.y < f64::from(self.bottom())
    }
}

/// Which external side of its zone a validated barrier sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

/// A validated pointer barrier on an external edge of one zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Barrier {
    pub id: u32,
    pub edge: Edge,
    /// Coordinate along the axis perpendicular to the barrier (x for vertical, y for horizontal).
    pub coord: i32,
    /// Inclusive span along the barrier (`min..=max`).
    pub start: i32,
    pub end: i32,
}

/// Raw barrier parameters from `SetPointerBarriers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawBarrier {
    pub id: u32,
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

/// Picks the barriers of one `SetPointerBarriers` call: the valid ones (see [`validate_barrier`]) with an id not used
/// before in the call, if the call was for the current zones. Returns them and the non-zero ids of the others, for
/// `failed_barriers`. Looks at no more than [`MAX_BARRIERS`] (the portal turns longer lists away).
pub fn select_barriers(raw: Vec<RawBarrier>, zones: &[Zone], current_zones: bool) -> (Vec<Barrier>, Vec<u32>) {
    let mut accepted = Vec::new();
    let mut failed = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw.into_iter().take(MAX_BARRIERS) {
        let barrier = if current_zones && seen.insert(raw.id) { validate_barrier(raw, zones) } else { None };
        match barrier {
            Some(barrier) => accepted.push(barrier),
            None if raw.id != 0 => failed.push(raw.id),
            None => {}
        }
    }
    (accepted, failed)
}

/// Validates a barrier against `zones`. Returns `Some(Barrier)` if it sits cleanly on an external boundary of a
/// single zone, or `None` if it should be reported in `failed_barriers`.
pub fn validate_barrier(raw: RawBarrier, zones: &[Zone]) -> Option<Barrier> {
    if raw.id == 0 {
        return None;
    }
    let horizontal = raw.y1 == raw.y2 && raw.x1 != raw.x2;
    let vertical = raw.x1 == raw.x2 && raw.y1 != raw.y2;
    if !horizontal && !vertical {
        return None;
    }
    if horizontal {
        let y = raw.y1;
        let (start, end) = (raw.x1.min(raw.x2), raw.x1.max(raw.x2));
        for &z in zones {
            if start < z.x || end > z.right() {
                continue;
            }
            if y == z.y && !touches_zone_above(zones, y, start, end) {
                return Some(Barrier { id: raw.id, edge: Edge::Top, coord: y, start, end });
            }
            if y == z.bottom() && !touches_zone_below(zones, y, start, end) {
                return Some(Barrier { id: raw.id, edge: Edge::Bottom, coord: y, start, end });
            }
        }
    } else {
        let x = raw.x1;
        let (start, end) = (raw.y1.min(raw.y2), raw.y1.max(raw.y2));
        for &z in zones {
            if start < z.y || end > z.bottom() {
                continue;
            }
            if x == z.x && !touches_zone_left(zones, x, start, end) {
                return Some(Barrier { id: raw.id, edge: Edge::Left, coord: x, start, end });
            }
            if x == z.right() && !touches_zone_right(zones, x, start, end) {
                return Some(Barrier { id: raw.id, edge: Edge::Right, coord: x, start, end });
            }
        }
    }
    None
}

fn spans_overlap(a_start: i32, a_end: i32, b_start: i32, b_end: i32) -> bool {
    a_start < b_end && b_start < a_end
}

fn touches_zone_above(zones: &[Zone], y: i32, start: i32, end: i32) -> bool {
    zones.iter().any(|z| z.bottom() == y && spans_overlap(start, end, z.x, z.right()))
}

fn touches_zone_below(zones: &[Zone], y: i32, start: i32, end: i32) -> bool {
    zones.iter().any(|z| z.y == y && spans_overlap(start, end, z.x, z.right()))
}

fn touches_zone_left(zones: &[Zone], x: i32, start: i32, end: i32) -> bool {
    zones.iter().any(|z| z.right() == x && spans_overlap(start, end, z.y, z.bottom()))
}

fn touches_zone_right(zones: &[Zone], x: i32, start: i32, end: i32) -> bool {
    zones.iter().any(|z| z.x == x && spans_overlap(start, end, z.y, z.bottom()))
}

/// Checks if a pointer move from `from` to unclamped `to` crosses any barrier toward the outside of its zone.
/// Returns the first triggered barrier's ID.
pub fn crossed_barrier(barriers: &[Barrier], from: Point<f64, Logical>, to: Point<f64, Logical>) -> Option<u32> {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    for b in barriers {
        let c = f64::from(b.coord);
        let lo = f64::from(b.start);
        // Spec: a horizontal barrier x1=0..x2=1919 covers pixels [0, 1920) (inclusive of the last pixel's width).
        let hi = f64::from(b.end) + 1.0;
        let hit = match b.edge {
            Edge::Left if dx < 0.0 && from.x >= c && to.x < c => {
                let t = ((c - from.x) / dx).clamp(0.0, 1.0);
                let y = from.y + dy * t;
                y >= lo && y <= hi
            }
            Edge::Right if dx > 0.0 && from.x <= c && to.x >= c => {
                let t = ((c - from.x) / dx).clamp(0.0, 1.0);
                let y = from.y + dy * t;
                y >= lo && y <= hi
            }
            Edge::Top if dy < 0.0 && from.y >= c && to.y < c => {
                let t = ((c - from.y) / dy).clamp(0.0, 1.0);
                let x = from.x + dx * t;
                x >= lo && x <= hi
            }
            Edge::Bottom if dy > 0.0 && from.y <= c && to.y >= c => {
                let t = ((c - from.y) / dy).clamp(0.0, 1.0);
                let x = from.x + dx * t;
                x >= lo && x <= hi
            }
            _ => false,
        };
        if hit {
            return Some(b.id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dual_monitors() -> Vec<Zone> {
        vec![Zone { width: 1920, height: 1080, x: 0, y: 0 }, Zone { width: 1920, height: 1080, x: 1920, y: 0 }]
    }

    #[test]
    fn accepts_spec_external_barriers_and_rejects_internal_or_diagonal() {
        let zones = dual_monitors();
        // Spec examples:
        assert_eq!(
            validate_barrier(RawBarrier { id: 1, x1: 0, y1: 0, x2: 1919, y2: 0 }, &zones).map(|b| b.edge),
            Some(Edge::Top)
        );
        assert_eq!(
            validate_barrier(RawBarrier { id: 2, x1: 0, y1: 1080, x2: 1919, y2: 1080 }, &zones).map(|b| b.edge),
            Some(Edge::Bottom)
        );
        assert_eq!(
            validate_barrier(RawBarrier { id: 3, x1: 0, y1: 0, x2: 0, y2: 1079 }, &zones).map(|b| b.edge),
            Some(Edge::Left)
        );
        assert_eq!(
            validate_barrier(RawBarrier { id: 4, x1: 3840, y1: 0, x2: 3840, y2: 1079 }, &zones).map(|b| b.edge),
            Some(Edge::Right)
        );
        // Internal boundary between left and right monitors must be rejected.
        assert_eq!(validate_barrier(RawBarrier { id: 5, x1: 1920, y1: 0, x2: 1920, y2: 1079 }, &zones), None);
        // Diagonal barrier must be rejected.
        assert_eq!(validate_barrier(RawBarrier { id: 6, x1: 0, y1: 0, x2: 100, y2: 100 }, &zones), None);
        // Zero id must be rejected.
        assert_eq!(validate_barrier(RawBarrier { id: 0, x1: 0, y1: 0, x2: 0, y2: 1079 }, &zones), None);
        // Spanning across two zones must be rejected (must be within one zone).
        assert_eq!(validate_barrier(RawBarrier { id: 7, x1: 0, y1: 0, x2: 3839, y2: 0 }, &zones), None);
    }

    #[test]
    fn selects_at_most_the_limit_of_distinct_valid_barriers() {
        let zones = vec![Zone { width: 1280, height: 720, x: 0, y: 0 }];
        let right = |id| RawBarrier { id, x1: 1280, y1: 0, x2: 1280, y2: 719 };
        let (accepted, failed) = select_barriers(vec![right(1), right(1), right(2), right(0)], &zones, true);
        assert_eq!(accepted.iter().map(|b| b.id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(failed, [1]);
        let (accepted, failed) = select_barriers(vec![right(1)], &zones, false);
        assert!(accepted.is_empty());
        assert_eq!(failed, [1]);
        let (accepted, failed) = select_barriers((1..=10_000).map(right).collect(), &zones, true);
        assert_eq!(accepted.len(), MAX_BARRIERS);
        assert!(failed.is_empty());
    }

    #[test]
    fn detects_crossing_external_barriers() {
        let zones = vec![Zone { width: 1280, height: 720, x: 0, y: 0 }];
        let right = validate_barrier(RawBarrier { id: 10, x1: 1280, y1: 0, x2: 1280, y2: 719 }, &zones).unwrap();
        let left = validate_barrier(RawBarrier { id: 11, x1: 0, y1: 0, x2: 0, y2: 719 }, &zones).unwrap();
        let top = validate_barrier(RawBarrier { id: 12, x1: 0, y1: 0, x2: 1279, y2: 0 }, &zones).unwrap();
        let bottom = validate_barrier(RawBarrier { id: 13, x1: 0, y1: 720, x2: 1279, y2: 720 }, &zones).unwrap();
        let barriers = [right, left, top, bottom];

        // Moving right past the right edge.
        assert_eq!(crossed_barrier(&barriers, (1275.0, 300.0).into(), (1285.0, 300.0).into()), Some(10));
        // Staying inside does not cross.
        assert_eq!(crossed_barrier(&barriers, (1270.0, 300.0).into(), (1279.0, 300.0).into()), None);
        // Moving left past left edge.
        assert_eq!(crossed_barrier(&barriers, (2.0, 100.0).into(), (-5.0, 100.0).into()), Some(11));
        // Moving up past top edge.
        assert_eq!(crossed_barrier(&barriers, (500.0, 1.0).into(), (500.0, -3.0).into()), Some(12));
        // Moving down past bottom edge.
        assert_eq!(crossed_barrier(&barriers, (500.0, 719.0).into(), (500.0, 725.0).into()), Some(13));
    }
}
