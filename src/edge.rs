//! Geometry of crossing from one laptop's screens to the other's.
use crate::net::wire::Side;

/// Left and top are inside, right and bottom just outside.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub l: f64,
    pub t: f64,
    pub r: f64,
    pub b: f64,
}

pub type Point = (f64, f64);

impl Rect {
    pub fn contains(&self, p: Point) -> bool {
        p.0 >= self.l && p.0 < self.r && p.1 >= self.t && p.1 < self.b
    }

    fn nearest(&self, p: Point) -> Point {
        (p.0.clamp(self.l, self.r - 1.0), p.1.clamp(self.t, self.b - 1.0))
    }
}

fn bounds(screens: &[Rect]) -> Rect {
    screens.iter().copied().reduce(|a, b| Rect { l: a.l.min(b.l), t: a.t.min(b.t), r: a.r.max(b.r), b: a.b.max(b.b) }).unwrap_or(Rect { l: 0.0, t: 0.0, r: 1.0, b: 1.0 })
}

/// Keeps a point on the screens.
pub fn clamp(screens: &[Rect], p: Point) -> Point {
    if screens.iter().any(|s| s.contains(p)) {
        return p;
    }
    let dist = |q: Point| (q.0 - p.0).powi(2) + (q.1 - p.1).powi(2);
    screens.iter().map(|s| s.nearest(p)).min_by(|a, b| dist(*a).total_cmp(&dist(*b))).unwrap_or(p)
}

/// Did a move from `from` towards `to` push out of the desktop on `side`? Returns the position
/// along that edge as 0..=65535. `corner` pixels at both ends never let go, because people throw
/// the mouse there to hit close buttons and hot corners.
pub fn crossing(screens: &[Rect], from: Point, to: Point, side: Side, corner: f64) -> Option<u16> {
    let here = clamp(screens, from);
    let s = screens.iter().find(|s| s.contains(here))?;
    let (out, probe) = match side {
        Side::Left => (to.0 < s.l, (s.l - 1.0, here.1)),
        Side::Right => (to.0 >= s.r, (s.r, here.1)),
        Side::Top => (to.1 < s.t, (here.0, s.t - 1.0)),
        Side::Bottom => (to.1 >= s.b, (here.0, s.b)),
    };
    if !out || screens.iter().any(|o| o.contains(probe)) {
        return None;
    }
    let all = bounds(screens);
    let (v, lo, hi, a, b) = match side {
        Side::Left | Side::Right => (to.1.clamp(s.t, s.b - 1.0), all.t, all.b, s.t, s.b),
        _ => (to.0.clamp(s.l, s.r - 1.0), all.l, all.r, s.l, s.r),
    };
    if v < a + corner || v >= b - corner {
        return None;
    }
    Some(((v - lo) / (hi - lo) * 65535.0).round() as u16)
}

/// Where the pointer appears when it arrives over `side`.
pub fn arrival(screens: &[Rect], side: Side, pos: u16, inset: f64) -> Point {
    let all = bounds(screens);
    let f = pos as f64 / 65535.0;
    let (x, y) = (all.l + (all.r - all.l) * f, all.t + (all.b - all.t) * f);
    // Start from the outermost screen that exists at this height, for uneven arrangements.
    let hit = |s: &&Rect| match side {
        Side::Left | Side::Right => y >= s.t && y < s.b,
        _ => x >= s.l && x < s.r,
    };
    let s = match side {
        Side::Left => screens.iter().filter(hit).min_by(|a, b| a.l.total_cmp(&b.l)),
        Side::Right => screens.iter().filter(hit).max_by(|a, b| a.r.total_cmp(&b.r)),
        Side::Top => screens.iter().filter(hit).min_by(|a, b| a.t.total_cmp(&b.t)),
        Side::Bottom => screens.iter().filter(hit).max_by(|a, b| a.b.total_cmp(&b.b)),
    }
    .unwrap_or(&all);
    match side {
        Side::Left => s.nearest((s.l + inset, y)),
        Side::Right => s.nearest((s.r - 1.0 - inset, y)),
        Side::Top => s.nearest((x, s.t + inset)),
        Side::Bottom => s.nearest((x, s.b - 1.0 - inset)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: Rect = Rect { l: 0.0, t: 0.0, r: 1920.0, b: 1080.0 };

    #[test]
    fn one_screen() {
        let s = [HD];
        assert_eq!(crossing(&s, (1919.0, 540.0), (1925.0, 540.0), Side::Right, 40.0), Some(32768));
        assert_eq!(crossing(&s, (1900.0, 540.0), (1919.0, 540.0), Side::Right, 40.0), None);
        assert_eq!(crossing(&s, (1919.0, 5.0), (1925.0, 5.0), Side::Right, 40.0), None, "corner");
        assert_eq!(crossing(&s, (0.0, 540.0), (-3.0, 540.0), Side::Right, 40.0), None, "wrong side");
        assert_eq!(crossing(&s, (0.0, 540.0), (-3.0, 540.0), Side::Left, 40.0), Some(32768));
        assert!(crossing(&s, (900.0, 0.0), (900.0, -2.0), Side::Top, 0.0).is_some());
        assert!(crossing(&s, (900.0, 1079.0), (900.0, 1080.0), Side::Bottom, 0.0).is_some());
    }

    #[test]
    fn only_the_outer_edge_counts() {
        let right = Rect { l: 1920.0, t: 200.0, r: 3200.0, b: 920.0 };
        let s = [HD, right];
        assert_eq!(crossing(&s, (1919.0, 500.0), (1930.0, 500.0), Side::Right, 0.0), None);
        assert!(crossing(&s, (3199.0, 500.0), (3205.0, 500.0), Side::Right, 0.0).is_some());
        // Beside the smaller screen the big one has a free edge.
        assert!(crossing(&s, (1919.0, 100.0), (1930.0, 100.0), Side::Right, 0.0).is_some());
        assert_eq!(arrival(&s, Side::Right, 0, 2.0), (1917.0, 0.0));
        assert_eq!(arrival(&s, Side::Right, 32768, 2.0).0, 3197.0);
    }

    #[test]
    fn there_and_back_ends_at_the_same_height() {
        let mac = [Rect { l: 0.0, t: 0.0, r: 1512.0, b: 982.0 }];
        for y in [50.0, 300.0, 1000.0] {
            let pos = crossing(&[HD], (1919.0, y), (1921.0, y), Side::Right, 40.0).unwrap();
            let p = arrival(&mac, Side::Left, pos, 1.0);
            assert_eq!(p.0, 1.0);
            let back = crossing(&mac, p, (-1.0, p.1), Side::Left, 0.0).unwrap();
            let q = arrival(&[HD], Side::Right, back, 1.0);
            assert!((q.1 - y).abs() <= 1.0, "{y} became {}", q.1);
        }
    }

    #[test]
    fn clamping() {
        assert_eq!(clamp(&[HD], (5000.0, -9.0)), (1919.0, 0.0));
        assert_eq!(clamp(&[HD], (10.5, 20.5)), (10.5, 20.5));
    }
}
