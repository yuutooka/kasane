//! Text geometry in physical pixels. The caller owns the coordinate frame; no DPI conversion here.
use super::Rect;

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Quad(pub [[f32; 2]; 4]);

impl Quad {
    pub fn from_rect(r: Rect) -> Self {
        let (x, y, w, h) = (r.x as f32, r.y as f32, r.w as f32, r.h as f32);
        Self([[x, y], [x + w, y], [x + w, y + h], [x, y + h]])
    }

    pub fn translated(self, dx: f32, dy: f32) -> Self {
        Self(self.0.map(|[x, y]| [x + dx, y + dy]))
    }

    pub fn angle(self) -> f32 {
        let [a, b, _, _] = self.0;
        (b[1] - a[1]).atan2(b[0] - a[0]).to_degrees()
    }

    /// Clockwise in screen coordinates, convex, non-degenerate, and safe to convert to integer pixels.
    pub fn valid(self) -> bool {
        if !self.0.iter().flatten().all(|v| v.is_finite() && v.abs() <= 10_000_000.0) {
            return false;
        }
        (0..4).all(|i| {
            let (a, b, c) = (self.0[i], self.0[(i + 1) % 4], self.0[(i + 2) % 4]);
            (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]) > 1e-4
        })
    }

    pub fn bounds(self) -> Rect {
        if !self.valid() {
            return Rect::default();
        }
        let min = |k| self.0.iter().map(|p| p[k]).fold(f32::INFINITY, f32::min).floor() as i32;
        let max = |k| self.0.iter().map(|p| p[k]).fold(f32::NEG_INFINITY, f32::max).ceil() as i32;
        let (x, y) = (min(0), min(1));
        Rect { x, y, w: max(0) - x, h: max(1) - y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct LineGeometry {
    pub quad: Quad,
    pub baseline: [[f32; 2]; 2],
}

impl LineGeometry {
    pub fn plane(self) -> Option<TextPlane> {
        if !self.quad.valid() {
            return None;
        }
        let plane = TextPlane::from_baseline(self.baseline)?;
        // A baseline must run in the same reading direction as the top edge.
        let [a, b, _, _] = self.quad.0;
        if (b[0] - a[0]) * plane.along[0] + (b[1] - a[1]) * plane.along[1] <= 0.0 {
            return None;
        }
        Some(plane)
    }

    pub fn translated(self, dx: f32, dy: f32) -> Self {
        Self { quad: self.quad.translated(dx, dy), baseline: self.baseline.map(|[x, y]| [x + dx, y + dy]) }
    }

    /// Physical length and thickness, independent of the axis-aligned enclosing box.
    pub fn size(self) -> Option<[f32; 2]> {
        let plane = self.plane()?;
        let points = self.quad.0.map(|p| plane.to_local(p));
        Some([0, 1].map(|k| {
            points.iter().map(|p| p[k]).fold(f32::NEG_INFINITY, f32::max)
                - points.iter().map(|p| p[k]).fold(f32::INFINITY, f32::min)
        }))
    }
}

/// An orthonormal frame: rotation and translation only. Positive angles turn clockwise on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextPlane {
    pub origin: [f32; 2],
    pub along: [f32; 2],
    pub down: [f32; 2],
}

impl TextPlane {
    pub fn from_baseline([a, b]: [[f32; 2]; 2]) -> Option<Self> {
        if ![a, b].iter().flatten().all(|v| v.is_finite() && v.abs() <= 10_000_000.0) {
            return None;
        }
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy);
        if len < 0.01 {
            return None;
        }
        let along = [dx / len, dy / len];
        Some(Self { origin: a, along, down: [-along[1], along[0]] })
    }

    pub fn to_image(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|k| self.origin[k] + x * self.along[k] + y * self.down[k])
    }

    pub fn to_local(self, p: [f32; 2]) -> [f32; 2] {
        let (x, y) = (p[0] - self.origin[0], p[1] - self.origin[1]);
        [x * self.along[0] + y * self.along[1], x * self.down[0] + y * self.down[1]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_bounds_enclose_all_corners() {
        let q = Quad([[-2.8, 0.8], [1.2, 0.8], [1.2, 2.2], [-2.8, 2.2]]);
        assert_eq!(q.bounds(), Rect { x: -3, y: 0, w: 5, h: 3 });
    }

    #[test]
    fn rotation_preserves_local_size_and_round_trips() {
        for deg in [0.0f32, -30.0, -15.0, -5.0, 5.0, 15.0, 30.0] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let t = deg.to_radians();
                let p =
                    TextPlane::from_baseline([[-123.25, 67.75], [-123.25 + t.cos() * 400.0, 67.75 + t.sin() * 400.0]])
                        .unwrap();
                let g = LineGeometry {
                    quad: Quad(
                        [[0.0, -16.0], [400.0, -16.0], [400.0, 4.0], [0.0, 4.0]]
                            .map(|[x, y]| p.to_image([x * scale, y * scale])),
                    ),
                    baseline: [p.origin, p.to_image([400.0 * scale, 0.0])],
                };
                let size = g.size().unwrap();
                assert!((size[0] - 400.0 * scale).abs() < 0.01);
                assert!((size[1] - 20.0 * scale).abs() < 0.01);
                for q in g.quad.0 {
                    let round = p.to_image(p.to_local(q));
                    assert!((round[0] - q[0]).abs() < 0.01 && (round[1] - q[1]).abs() < 0.01);
                }
                let shifted = g.translated(1920.0, -200.0);
                assert!((shifted.size().unwrap()[1] - size[1]).abs() < 0.01);
            }
        }
    }

    #[test]
    fn invalid_geometry_is_rejected() {
        assert!(TextPlane::from_baseline([[0.0; 2]; 2]).is_none());
        assert!(TextPlane::from_baseline([[f32::NAN, 0.0], [10.0, 0.0]]).is_none());
        assert!(!Quad([[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]]).valid());
        assert_eq!(Quad([[f32::INFINITY; 2]; 4]).bounds(), Rect::default());
    }
}
