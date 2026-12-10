//! Screen-space repair for a single rotated line on a flat or smoothly graded surface.
//! Rectification is for analysis only; repaired background pixels are evaluated on the original screen.
use super::{
    erase::{self, Bx, Rgb},
    ground::{self, Recipe},
};
use crate::geom::{LineGeometry, Rect};

#[derive(Clone)]
pub struct Spec {
    pub line: LineGeometry,
    pub forbidden: Vec<Rect>,
    pub em: f32,
}

pub struct Analysis {
    pub local: Rgb,
    pub inner: Bx,
    pub plane: [[f32; 3]; 3],
    pub mask: Vec<u8>,
    pub repaired: Rgb,
}

pub fn analyze(px: &[u8], w: usize, h: usize, spec: &Spec) -> Option<Analysis> {
    if w == 0
        || h == 0
        || w.checked_mul(h)?.checked_mul(4)? != px.len()
        || !spec.em.is_finite()
        || !(4.0..=256.0).contains(&spec.em)
    {
        return None;
    }
    let basis = spec.line.plane()?;
    let points = spec.line.quad.0.map(|p| basis.to_local(p));
    let lo = |k| points.iter().map(|p| p[k]).fold(f32::INFINITY, f32::min);
    let hi = |k| points.iter().map(|p| p[k]).fold(f32::NEG_INFINITY, f32::max);
    let pad = (0.6 * spec.em).ceil().max(6.0);
    let start = [(lo(0) - pad).floor(), (lo(1) - pad).floor()];
    let (lw, lh) = ((hi(0) + pad - start[0]).ceil() as usize, (hi(1) + pad - start[1]).ceil() as usize);
    if lw < 8 || lh < 8 || lw.checked_mul(lh)? > 1_048_576 {
        return None;
    }
    let inner = (
        (lo(0) - start[0]).floor() as usize,
        (lo(1) - start[1]).floor() as usize,
        (hi(0) - start[0]).ceil() as usize,
        (hi(1) - start[1]).ceil() as usize,
    );
    let mut local = Rgb { w: lw, h: lh, px: Vec::with_capacity(lw * lh) };
    for y in 0..lh {
        for x in 0..lw {
            let p = basis.to_image([start[0] + x as f32 + 0.5, start[1] + y as f32 + 0.5]);
            // All four bilinear donors must be inside the capture and outside other UI/text.
            let (sx, sy) = (p[0] - 0.5, p[1] - 0.5);
            if sx < 0.0 || sy < 0.0 || sx + 1.0 >= w as f32 || sy + 1.0 >= h as f32 {
                return None;
            }
            if spec.forbidden.iter().any(|r| {
                p[0] >= (r.x - 1) as f32
                    && p[0] < (r.x + r.w + 1) as f32
                    && p[1] >= (r.y - 1) as f32
                    && p[1] < (r.y + r.h + 1) as f32
            }) {
                return None;
            }
            let (ix, iy) = (sx.floor() as usize, sy.floor() as usize);
            let (fx, fy) = (sx.fract(), sy.fract());
            let mut c = [0.0; 3];
            for (dx, dy, weight) in
                [(0, 0, (1.0 - fx) * (1.0 - fy)), (1, 0, fx * (1.0 - fy)), (0, 1, (1.0 - fx) * fy), (1, 1, fx * fy)]
            {
                for k in 0..3 {
                    c[k] += px[((iy + dy) * w + ix + dx) * 4 + k] as f32 * weight;
                }
            }
            local.px.push(c);
        }
    }
    let er = erase::erase_with(&local, inner, 1, erase::Hint::Lines(&[inner], 2));
    // Reject structured/grainy backgrounds until their screen-space donor handling is implemented.
    if er.sigma > 6.0 {
        return None;
    }
    let mut ring_error = Vec::new();
    for y in 0..lh {
        for x in 0..lw {
            if x >= 3 && y >= 3 && x + 3 < lw && y + 3 < lh {
                continue;
            }
            ring_error.push(
                (0..3)
                    .map(|k| {
                        (local.px[y * lw + x][k]
                            - (er.plane[k][0] + er.plane[k][1] * x as f32 + er.plane[k][2] * y as f32))
                            .abs()
                    })
                    .fold(0.0, f32::max),
            );
        }
    }
    ring_error.sort_by(f32::total_cmp);
    if ring_error[ring_error.len() * 9 / 10] > 4.0 {
        return None;
    }
    let mut mask = vec![0u8; w * h];
    let mut repaired = Rgb::from_bgra(w, h, px);
    for y in 0..h {
        for x in 0..w {
            let p = basis.to_local([x as f32 + 0.5, y as f32 + 0.5]);
            let (lx, ly) = (p[0] - start[0], p[1] - start[1]);
            // Sample the mask conservatively so reverse projection cannot leave holes in strokes.
            let (ix, iy) = ((lx - 0.5).floor() as i32, (ly - 0.5).floor() as i32);
            if !(0..2).any(|dy| {
                (0..2).any(|dx| {
                    let (a, b) = (ix + dx, iy + dy);
                    a >= 0 && b >= 0 && a < lw as i32 && b < lh as i32 && er.mask[b as usize * lw + a as usize] != 0
                })
            }) {
                continue;
            }
            // Keep repair inside the source band plus a small outline allowance.
            if p[0] < lo(0) - 3.0 || p[0] > hi(0) + 3.0 || p[1] < lo(1) - 3.0 || p[1] > hi(1) + 3.0 {
                continue;
            }
            let i = y * w + x;
            mask[i] = 1;
            repaired.px[i] = [0, 1, 2].map(|k| {
                (er.plane[k][0] + er.plane[k][1] * (lx - 0.5) + er.plane[k][2] * (ly - 0.5)).clamp(0.0, 255.0)
            });
        }
    }
    Some(Analysis { local, inner, plane: er.plane, mask, repaired })
}

pub fn recipe(w: usize, h: usize, spec: Spec, a: &Analysis) -> Recipe {
    Recipe {
        w,
        h,
        shape: a.mask.iter().map(|&m| if m == 0 { 0 } else { 255 }).collect(),
        mask: a.mask.clone(),
        inner: (0, 0, w, h),
        analysis: (0, 0, w, h),
        em: spec.em,
        face: None,
        oriented: Some(spec),
    }
}

pub fn rebuild(px: &[u8], r: &Recipe, spec: &Spec) -> Option<Vec<u8>> {
    let a = analyze(px, r.w, r.h, spec)?;
    Some(ground::compose(&a.repaired, &r.shape))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{Quad, TextPlane};
    #[test]
    fn rotated_repair_preserves_background_and_outside_pixels() {
        for angle in [-30.0f32, -15.0, 0.0, 15.0, 30.0] {
            let t = angle.to_radians();
            let b =
                TextPlane::from_baseline([[80.0, 130.0], [80.0 + 160.0 * t.cos(), 130.0 + 160.0 * t.sin()]]).unwrap();
            let spec = Spec {
                line: LineGeometry {
                    quad: Quad([[0.0, -16.0], [160.0, -16.0], [160.0, 4.0], [0.0, 4.0]].map(|p| b.to_image(p))),
                    baseline: [b.origin, b.to_image([160.0, 0.0])],
                },
                forbidden: Vec::new(),
                em: 20.0,
            };
            let (w, h) = (320, 240);
            for offset in [0.0, 30.0] {
                let mut px = vec![0u8; w * h * 4];
                let mut original_ink = vec![false; w * h];
                for y in 0..h {
                    for x in 0..w {
                        let p = b.to_local([x as f32 + 0.5, y as f32 + 0.5]);
                        let ink = p[0] >= 4.0 && p[0] < 156.0 && p[1] > -13.0 && p[1] < 1.0 && (p[0] as i32) % 12 < 5;
                        original_ink[y * w + x] = ink;
                        let bg = (100.0 + offset + x as f32 * 0.08 + y as f32 * 0.05).round() as u8;
                        px[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[if ink { 230 } else { bg }; 4]);
                    }
                }
                let a = analyze(&px, w, h, &spec).unwrap();
                for i in 0..w * h {
                    if original_ink[i] {
                        assert_eq!(a.mask[i], 1, "missed original at {angle}");
                    }
                    if a.mask[i] == 0 {
                        assert_eq!(a.repaired.px[i], [px[i * 4] as f32; 3]);
                    } else {
                        let bg = 100.0 + offset + (i % w) as f32 * 0.08 + (i / w) as f32 * 0.05;
                        assert!((a.repaired.px[i][0] - bg).abs() < 3.0, "incorrect plane at {angle}");
                    }
                }
                let r = recipe(w, h, spec.clone(), &a);
                assert_eq!(rebuild(&px, &r, &spec).unwrap().len(), w * h * 4);
                let mut blocked = spec.clone();
                blocked.forbidden.push(Rect { x: 80, y: 95, w: 20, h: 20 });
                assert!(analyze(&px, w, h, &blocked).is_none());
                let mut noisy = px.clone();
                for n in 0..w * h {
                    for k in 0..3 {
                        noisy[n * 4 + k] = if (n % w + n / w) % 2 == 0 { 30 } else { 210 };
                    }
                }
                assert!(analyze(&noisy, w, h, &spec).is_none(), "structured donors must be rejected");
            }
        }
    }
}
