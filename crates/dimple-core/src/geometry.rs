//! Integer geometry used for monitor, selection, and image coordinates.
//!
//! Rectangles are half-open: `[left, top, right, bottom)`. All geometry in this
//! module is expressed in physical pixels unless a caller explicitly documents
//! otherwise. Invalid (negative-sized) rectangles are treated as empty.

/// A point in integer coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PointI {
    pub x: i32,
    pub y: i32,
}

impl PointI {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// Translates the point, saturating at the `i32` bounds.
    pub const fn offset(&self, dx: i32, dy: i32) -> Self {
        Self {
            x: self.x.saturating_add(dx),
            y: self.y.saturating_add(dy),
        }
    }
}

/// A non-negative size in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SizeU {
    pub width: u32,
    pub height: u32,
}

impl SizeU {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// A half-open integer rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Builds a rectangle from a top-left origin and signed extents.
    ///
    /// Coordinates saturate at the `i32` bounds instead of wrapping.
    pub const fn from_xywh(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x.saturating_add(width),
            bottom: y.saturating_add(height),
        }
    }

    /// Builds a rectangle with a top-left origin and unsigned extents.
    pub fn from_origin_size(origin: PointI, size: SizeU) -> Self {
        let width = i32::try_from(size.width).unwrap_or(i32::MAX);
        let height = i32::try_from(size.height).unwrap_or(i32::MAX);
        Self::from_xywh(origin.x, origin.y, width, height)
    }

    /// Width of the rectangle, saturating negative extents to zero.
    pub const fn width(&self) -> i32 {
        let width = self.right.saturating_sub(self.left);
        if width > 0 { width } else { 0 }
    }

    /// Height of the rectangle, saturating negative extents to zero.
    pub const fn height(&self) -> i32 {
        let height = self.bottom.saturating_sub(self.top);
        if height > 0 { height } else { 0 }
    }

    pub const fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    /// Returns the intersection, or `None` when the rectangles do not overlap.
    pub const fn intersect(&self, other: &Self) -> Option<Self> {
        let left = if self.left > other.left {
            self.left
        } else {
            other.left
        };
        let top = if self.top > other.top {
            self.top
        } else {
            other.top
        };
        let right = if self.right < other.right {
            self.right
        } else {
            other.right
        };
        let bottom = if self.bottom < other.bottom {
            self.bottom
        } else {
            other.bottom
        };

        if right <= left || bottom <= top {
            None
        } else {
            Some(Self::new(left, top, right, bottom))
        }
    }

    /// Returns true if the point lies inside the half-open rectangle.
    pub const fn contains_point(&self, point: PointI) -> bool {
        point.x >= self.left && point.x < self.right && point.y >= self.top && point.y < self.bottom
    }

    /// Translates the rectangle.
    pub const fn offset(&self, dx: i32, dy: i32) -> Self {
        Self {
            left: self.left.saturating_add(dx),
            top: self.top.saturating_add(dy),
            right: self.right.saturating_add(dx),
            bottom: self.bottom.saturating_add(dy),
        }
    }

    /// Converts an inclusive pixel drag between two points into a half-open
    /// rectangle clipped to `bounds`.
    ///
    /// Mouse coordinates refer to pixels, so dragging from `(x, y)` to the same
    /// pixel selects that single pixel: the right/bottom edge is advanced by
    /// one. A click or drag entirely outside `bounds` returns `None`.
    pub const fn from_inclusive_points(
        anchor: PointI,
        current: PointI,
        bounds: RectI,
    ) -> Option<Self> {
        let left = if anchor.x < current.x {
            anchor.x
        } else {
            current.x
        };
        let top = if anchor.y < current.y {
            anchor.y
        } else {
            current.y
        };
        let right = if anchor.x > current.x {
            anchor.x
        } else {
            current.x
        }
        .saturating_add(1);
        let bottom = if anchor.y > current.y {
            anchor.y
        } else {
            current.y
        }
        .saturating_add(1);

        let candidate = Self::new(left, top, right, bottom);
        candidate.intersect(&bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_xywh_uses_half_open_edges() {
        let rect = RectI::from_xywh(-10, 20, 30, 40);
        assert_eq!(rect, RectI::new(-10, 20, 20, 60));
        assert_eq!(rect.width(), 30);
        assert_eq!(rect.height(), 40);
    }

    #[test]
    fn invalid_rectangles_are_empty() {
        let rect = RectI::new(10, 10, 10, 20);
        assert!(rect.is_empty());
        assert_eq!(rect.width(), 0);
        assert_eq!(rect.height(), 10);
    }

    #[test]
    fn intersection_edges_do_not_overlap() {
        let a = RectI::new(0, 0, 10, 10);
        let b = RectI::new(10, 0, 20, 10);
        assert_eq!(a.intersect(&b), None);

        let c = RectI::new(5, 5, 15, 15);
        assert_eq!(a.intersect(&c), Some(RectI::new(5, 5, 10, 10)));
    }

    #[test]
    fn contains_point_is_half_open() {
        let rect = RectI::new(0, 0, 10, 10);
        assert!(rect.contains_point(PointI::new(0, 0)));
        assert!(rect.contains_point(PointI::new(9, 9)));
        assert!(!rect.contains_point(PointI::new(10, 9)));
        assert!(!rect.contains_point(PointI::new(-1, 0)));
    }

    #[test]
    fn offset_handles_negative_screen_coordinates() {
        let rect = RectI::new(0, 0, 100, 50).offset(-1920, -200);
        assert_eq!(rect, RectI::new(-1920, -200, -1820, -150));
    }

    #[test]
    fn inclusive_drag_selects_pixels_and_clips_to_bounds() {
        let bounds = RectI::new(0, 0, 100, 50);

        assert_eq!(
            RectI::from_inclusive_points(PointI::new(10, 20), PointI::new(10, 20), bounds),
            Some(RectI::new(10, 20, 11, 21))
        );
        assert_eq!(
            RectI::from_inclusive_points(PointI::new(30, 15), PointI::new(10, 5), bounds),
            Some(RectI::new(10, 5, 31, 16))
        );
        assert_eq!(
            RectI::from_inclusive_points(PointI::new(95, 45), PointI::new(150, 80), bounds),
            Some(RectI::new(95, 45, 100, 50))
        );
        assert_eq!(
            RectI::from_inclusive_points(PointI::new(100, 0), PointI::new(120, 10), bounds),
            None
        );
    }
}
