//! Erase the original text of one block: background model, text mask, fill. Pure CPU, f32 RGB.
//!
//! Region = text box + pad (>= 0.6 em; a ring closer than ~0.5 em gets contaminated by the glyphs).
//! Mask = (residual to a ring-initialised robust plane) ∪ (colours far more frequent inside the box than in
//! the band around it), cleaned of specks, dilated (1 px for smooth fills, 3 px before neural inpainting).
#![allow(dead_code)]
#![allow(clippy::needless_range_loop)] // 画素の処理は添字で書く方が読みやすい

#[derive(Clone)]
pub struct Rgb {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[f32; 3]>, // B, G, R
}

impl Rgb {
    pub fn from_bgra(w: usize, h: usize, bgra: &[u8]) -> Self {
        Rgb { w, h, px: bgra.chunks(4).map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect() }
    }
    pub fn to_bgra(&self) -> Vec<u8> {
        self.px
            .iter()
            .flat_map(|p| {
                [
                    p[0].round().clamp(0.0, 255.0) as u8,
                    p[1].round().clamp(0.0, 255.0) as u8,
                    p[2].round().clamp(0.0, 255.0) as u8,
                    255,
                ]
            })
            .collect()
    }
    #[inline]
    pub fn at(&self, x: usize, y: usize) -> [f32; 3] {
        self.px[y * self.w + x]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BgClass {
    /// flat colour or linear gradient: plane is exact
    Flat,
    /// smooth photo / soft shapes: push-pull (membrane-like) interpolation
    Smooth,
    /// stationary grain (noise, fabric, grass seen from afar): push-pull + matched grain
    Grain,
    /// structured texture (foliage, busy art): neural inpainting (async) or a chip
    Structured,
}

pub struct Erased {
    pub out: Rgb,
    pub mask: Vec<u8>,
    pub class: BgClass,
    pub sigma: f32,
    pub plane: [[f32; 3]; 3], // per channel: c0 + c1*x + c2*y (x,y in px)
    pub grain: f32,           // grain std of the band around the text (added back for BgClass::Grain)
}

/// Weighted least-squares plane per channel.
fn fit_plane(img: &Rgb, w: &[f32]) -> [[f32; 3]; 3] {
    let mut ata = [[0f64; 3]; 3];
    let mut atb = [[0f64; 3]; 3];
    for y in 0..img.h {
        for x in 0..img.w {
            let wt = w[y * img.w + x] as f64;
            if wt <= 0.0 {
                continue;
            }
            let a = [1.0, x as f64, y as f64];
            let p = img.at(x, y);
            for i in 0..3 {
                for j in 0..3 {
                    ata[i][j] += wt * a[i] * a[j];
                }
                for c in 0..3 {
                    atb[c][i] += wt * a[i] * p[c] as f64;
                }
            }
        }
    }
    let mut out = [[0f32; 3]; 3];
    for c in 0..3 {
        if let Some(s) = solve3(ata, atb[c]) {
            out[c] = [s[0] as f32, s[1] as f32, s[2] as f32];
        }
    }
    out
}

fn solve3(m: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(&m);
    if d.abs() < 1e-9 {
        // degenerate (e.g. one row): constant fit
        return if m[0][0] > 0.0 { Some([b[0] / m[0][0], 0.0, 0.0]) } else { None };
    }
    let mut r = [0f64; 3];
    for k in 0..3 {
        let mut mk = m;
        for i in 0..3 {
            mk[i][k] = b[i];
        }
        r[k] = det(&mk) / d;
    }
    Some(r)
}

#[inline]
fn plane_at(p: &[[f32; 3]; 3], x: usize, y: usize) -> [f32; 3] {
    let (x, y) = (x as f32, y as f32);
    [p[0][0] + p[0][1] * x + p[0][2] * y, p[1][0] + p[1][1] * x + p[1][2] * y, p[2][0] + p[2][1] * x + p[2][2] * y]
}

#[inline]
fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let k = v.len() / 2;
    v.select_nth_unstable_by(k, |a, b| a.partial_cmp(b).unwrap());
    v[k]
}

/// Inner box (x0,y0,x1,y1) in region coordinates.
pub type Bx = (usize, usize, usize, usize);

pub fn residual_mask(img: &Rgb, inner: Bx) -> (Vec<u8>, [[f32; 3]; 3], f32, Vec<f32>) {
    let (w, h) = (img.w, img.h);
    let k = 3usize;
    let ring: Vec<f32> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            if x < k || y < k || x >= w - k || y >= h - k {
                1.0
            } else {
                0.0
            }
        })
        .collect();
    let mut pl = fit_plane(img, &ring);
    let mut res: Vec<f32> = (0..w * h).map(|i| dist(img.px[i], plane_at(&pl, i % w, i / w))).collect();
    let mut rr: Vec<f32> = (0..w * h).filter(|&i| ring[i] > 0.0).map(|i| res[i]).collect();
    let sigma = (1.4826 * median(&mut rr)).max(1.0);
    let thr_bg = (3.0 * sigma).max(12.0);
    let wbg: Vec<f32> = res.iter().map(|&r| if r < thr_bg { 1.0 } else { 0.0 }).collect();
    pl = fit_plane(img, &wbg);
    for i in 0..w * h {
        res[i] = dist(img.px[i], plane_at(&pl, i % w, i / w));
    }
    let thr = (3.0 * sigma).max(10.0);
    let (x0, y0, x1, y1) = inner;
    let (gx0, gy0, gx1, gy1) = (x0.saturating_sub(2), y0.saturating_sub(2), (x1 + 2).min(w), (y1 + 2).min(h));
    let m: Vec<u8> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            (x >= gx0 && x < gx1 && y >= gy0 && y < gy1 && res[i] > thr) as u8
        })
        .collect();
    (m, pl, sigma, res)
}

/// Colours that are much more frequent inside the box than in the band around it.
pub fn colour_mask(img: &Rgb, inner: Bx) -> Vec<u8> {
    const B: usize = 12;
    let (w, h) = (img.w, img.h);
    let (x0, y0, x1, y1) = inner;
    let bin = |p: [f32; 3]| {
        let q = |v: f32| ((v / 256.0 * B as f32) as usize).min(B - 1);
        (q(p[0]) * B + q(p[1])) * B + q(p[2])
    };
    let mut hin = vec![0f32; B * B * B];
    let mut hout = vec![0f32; B * B * B];
    let mut idx = vec![0usize; w * h];
    let (mut nin, mut nout) = (0f32, 0f32);
    for y in 0..h {
        for x in 0..w {
            let b = bin(img.at(x, y));
            idx[y * w + x] = b;
            if x >= x0 && x < x1 && y >= y0 && y < y1 {
                hin[b] += 1.0;
                nin += 1.0;
            } else {
                hout[b] += 1.0;
                nout += 1.0;
            }
        }
    }
    // 3-tap smoothing along each colour axis
    let smooth = |h: &Vec<f32>| {
        let mut a = h.clone();
        for axis in 0..3 {
            let stride = [B * B, B, 1][axis];
            let src = a.clone();
            for i in 0..B * B * B {
                let c = (i / stride) % B;
                let mut s = src[i];
                let mut n = 1.0;
                if c > 0 {
                    s += src[i - stride];
                    n += 1.0;
                }
                if c + 1 < B {
                    s += src[i + stride];
                    n += 1.0;
                }
                a[i] = s / n;
            }
        }
        a
    };
    let (hin, hout) = (smooth(&hin), smooth(&hout));
    let lik: Vec<f32> = (0..B * B * B)
        .map(|i| {
            let a = hin[i] / nin.max(1.0);
            let b = hout[i] / nout.max(1.0);
            a / (a + 1.5 * b + 1e-6)
        })
        .collect();
    let mut m: Vec<u8> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            (x >= x0 && x < x1 && y >= y0 && y < y1 && lik[idx[i]] > 0.85) as u8
        })
        .collect();
    remove_specks(&mut m, w, h, 4);
    m
}

/// Remove 8-connected components smaller than `min` px.
pub fn remove_specks(m: &mut [u8], w: usize, h: usize, min: usize) {
    let mut seen = vec![false; w * h];
    let mut stack = Vec::new();
    let mut comp = Vec::new();
    for s in 0..w * h {
        if m[s] == 0 || seen[s] {
            continue;
        }
        comp.clear();
        stack.push(s);
        seen[s] = true;
        while let Some(i) = stack.pop() {
            comp.push(i);
            let (x, y) = ((i % w) as i64, (i / w) as i64);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                        continue;
                    }
                    let j = ny as usize * w + nx as usize;
                    if m[j] != 0 && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        if comp.len() < min {
            for &i in &comp {
                m[i] = 0;
            }
        }
    }
}

/// Disk dilation with radius r (separable square for r=1, disk otherwise).
pub fn dilate(m: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    if r == 0 {
        return m.to_vec();
    }
    let ri = r as i64;
    let offs: Vec<(i64, i64)> = (-ri..=ri)
        .flat_map(|dy| (-ri..=ri).map(move |dx| (dx, dy)))
        .filter(|(dx, dy)| dx * dx + dy * dy <= ri * ri + ri)
        .collect();
    let mut out = vec![0u8; w * h];
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            if m[(y * w as i64 + x) as usize] == 0 {
                continue;
            }
            for &(dx, dy) in &offs {
                let (nx, ny) = (x + dx, y + dy);
                if nx >= 0 && ny >= 0 && nx < w as i64 && ny < h as i64 {
                    out[(ny * w as i64 + nx) as usize] = 1;
                }
            }
        }
    }
    out
}

/// Push-pull hole filling: average down a pyramid with weights, then fill holes coarse-to-fine.
pub fn push_pull(img: &Rgb, hole: &[u8]) -> Rgb {
    struct Lv {
        w: usize,
        h: usize,
        c: Vec<[f32; 3]>,
        a: Vec<f32>,
    }
    let mut lv = vec![Lv {
        w: img.w,
        h: img.h,
        c: img.px.iter().zip(hole).map(|(p, &m)| if m == 0 { *p } else { [0.0; 3] }).collect(),
        a: hole.iter().map(|&m| if m == 0 { 1.0 } else { 0.0 }).collect(),
    }];
    while lv.last().unwrap().w > 1 || lv.last().unwrap().h > 1 {
        let l = lv.last().unwrap();
        let (w2, h2) = (l.w.div_ceil(2), l.h.div_ceil(2));
        let mut c = vec![[0f32; 3]; w2 * h2];
        let mut a = vec![0f32; w2 * h2];
        for y in 0..h2 {
            for x in 0..w2 {
                let mut s = [0f32; 3];
                let mut sa = 0f32;
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (xx, yy) = ((2 * x + dx).min(l.w - 1), (2 * y + dy).min(l.h - 1));
                    let i = yy * l.w + xx;
                    let wa = l.a[i];
                    sa += wa;
                    for k in 0..3 {
                        s[k] += l.c[i][k] * wa;
                    }
                }
                let i = y * w2 + x;
                if sa > 0.0 {
                    c[i] = [s[0] / sa, s[1] / sa, s[2] / sa];
                }
                a[i] = (sa / 4.0 * 2.0).min(1.0); // a pixel counts as known once half its children are
            }
        }
        lv.push(Lv { w: w2, h: h2, c, a });
    }
    // pull: blend the upsampled coarse level where the fine level is unknown
    for k in (0..lv.len() - 1).rev() {
        let (lo, hi) = lv.split_at_mut(k + 1);
        let fine = &mut lo[k];
        let coarse = &hi[0];
        for y in 0..fine.h {
            for x in 0..fine.w {
                // bilinear sample of the coarse level
                let fx = ((x as f32 + 0.5) / 2.0 - 0.5).max(0.0);
                let fy = ((y as f32 + 0.5) / 2.0 - 0.5).max(0.0);
                let (x0, y0) = (fx as usize, fy as usize);
                let (x1, y1) = ((x0 + 1).min(coarse.w - 1), (y0 + 1).min(coarse.h - 1));
                let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                let g = |xx: usize, yy: usize| coarse.c[yy * coarse.w + xx];
                let mut up = [0f32; 3];
                for c in 0..3 {
                    up[c] = g(x0, y0)[c] * (1.0 - tx) * (1.0 - ty)
                        + g(x1, y0)[c] * tx * (1.0 - ty)
                        + g(x0, y1)[c] * (1.0 - tx) * ty
                        + g(x1, y1)[c] * tx * ty;
                }
                let i = y * fine.w + x;
                let a = fine.a[i].min(1.0);
                for c in 0..3 {
                    fine.c[i][c] = fine.c[i][c] * a + up[c] * (1.0 - a);
                }
            }
        }
    }
    let mut out = img.clone();
    for i in 0..img.w * img.h {
        if hole[i] != 0 {
            out.px[i] = lv[0].c[i];
        }
    }
    out
}

/// Small deterministic RNG (xorshift) -> approx. N(0,1) via sum of 4 uniforms.
struct Rng(u32);
impl Rng {
    fn u(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32
    }
    fn n(&mut self) -> f32 {
        (self.u() + self.u() + self.u() + self.u() - 2.0) * 1.732
    }
}

/// High-pass statistics of the band outside the dilated text: grain std and its spatial stationarity.
fn band_texture(img: &Rgb, hole: &[u8]) -> (f32, f32) {
    let (w, h) = (img.w, img.h);
    let far = dilate(hole, w, h, 4);
    // high-pass: pixel minus 3x3 mean (luma)
    let luma = |p: [f32; 3]| 0.114 * p[0] + 0.587 * p[1] + 0.299 * p[2];
    let mut hp = Vec::new();
    let tile = 8usize;
    let mut tiles: Vec<(f32, f32)> = vec![(0.0, 0.0); w.div_ceil(tile) * h.div_ceil(tile)];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            if far[y * w + x] != 0 {
                continue;
            }
            let mut s = 0.0;
            for dy in 0..3 {
                for dx in 0..3 {
                    s += luma(img.at(x + dx - 1, y + dy - 1));
                }
            }
            let v = luma(img.at(x, y)) - s / 9.0;
            hp.push(v.abs());
            let t = &mut tiles[(y / tile) * w.div_ceil(tile) + x / tile];
            t.0 += v * v;
            t.1 += 1.0;
        }
    }
    let g = 1.4826 * median(&mut hp) * 1.2;
    let mut tstd: Vec<f32> = tiles.iter().filter(|t| t.1 >= 16.0).map(|t| (t.0 / t.1).sqrt()).collect();
    let mean = tstd.iter().sum::<f32>() / tstd.len().max(1) as f32;
    let var = tstd.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / tstd.len().max(1) as f32;
    let _ = median(&mut tstd);
    (g, var.sqrt() / mean.max(1e-3))
}

pub fn classify(sigma_plane: f32, grain: f32, cv: f32) -> BgClass {
    if sigma_plane < 3.0 {
        BgClass::Flat
    } else if grain < 2.5 {
        BgClass::Smooth
    } else if cv < 0.45 {
        BgClass::Grain
    } else {
        BgClass::Structured
    }
}

/// What else is known about where the text is (masks are the size of the region, boxes in region coordinates).
/// Measured in docs/research-2026-10-23-ink-precision.md.
#[derive(Clone, Copy)]
pub enum Hint<'a> {
    /// residual ∪ colour inside the box (the box is the only hint)
    None,
    /// the text lines' boxes and a margin `near` (px). Of residual ∪ colour, keep only the 8-connected
    /// components that touch a line box grown by `near` (icons and frames inside a UIA element's box stay), and
    /// within `near` of the kept components lower the residual threshold from max(3σ, 10) to max(1.5σ, 6)
    /// (the faint edge and the outside of an outline sit there; on a textured background 3σ misses them)
    Lines(&'a [Bx], usize),
    /// this mask instead of residual ∪ colour (experiments)
    Only(&'a [u8]),
    /// residual ∪ colour, kept only where this mask is set (experiments: fragile when the mask misses a part)
    Within(&'a [u8]),
    /// residual ∪ colour ∪ this mask (experiments)
    Plus(&'a [u8]),
}

/// Full erase of one region. `inner` = text box inside the region. `dil` = mask dilation radius.
pub fn erase(img: &Rgb, inner: Bx, dil: usize) -> Erased {
    erase_with(img, inner, dil, Hint::None)
}

pub fn erase_with(img: &Rgb, inner: Bx, dil: usize, hint: Hint) -> Erased {
    let (w, h) = (img.w, img.h);
    let (m_res, pl, sigma, res) = residual_mask(img, inner);
    let m = if let Hint::Only(k) = hint {
        k.to_vec()
    } else {
        let m_col = colour_mask(img, inner);
        let mut m: Vec<u8> = m_res.iter().zip(&m_col).map(|(a, b)| a | b).collect();
        match hint {
            Hint::Within(k) => m.iter_mut().zip(k).for_each(|(a, b)| *a &= (*b != 0) as u8),
            Hint::Plus(k) => m.iter_mut().zip(k).for_each(|(a, b)| *a |= (*b != 0) as u8),
            _ => {}
        }
        remove_specks(&mut m, w, h, 3);
        if let Hint::Lines(lines, near) = hint {
            let mut boxes = vec![0u8; w * h];
            for &(x0, y0, x1, y1) in lines {
                for y in y0.saturating_sub(near)..(y1 + near).min(h) {
                    for x in x0.saturating_sub(near)..(x1 + near).min(w) {
                        boxes[y * w + x] = 1;
                    }
                }
            }
            m = touching(&m, &boxes, w, h);
            let edge = dilate(&m, w, h, near);
            let low = (1.5 * sigma).max(6.0);
            for i in 0..w * h {
                if edge[i] != 0 && res[i] > low {
                    m[i] = 1;
                }
            }
        }
        m
    };
    let m = dilate(&m, w, h, dil);
    let (grain, cv) = band_texture(img, &m);
    let class = classify(sigma, grain, cv);
    let out = fill(img, &m, class, &pl, grain);
    Erased { out, mask: m, class, sigma, plane: pl, grain }
}

/// The 8-connected components of `m` that overlap `k` somewhere. Unlike cutting `m` pixel by pixel, a glyph
/// stays whole when `k` misses part of it.
pub fn touching(m: &[u8], k: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    let mut seen = vec![false; w * h];
    let (mut comp, mut stack) = (Vec::new(), Vec::new());
    for s0 in 0..w * h {
        if m[s0] == 0 || seen[s0] {
            continue;
        }
        comp.clear();
        stack.push(s0);
        seen[s0] = true;
        let mut hit = false;
        while let Some(i) = stack.pop() {
            comp.push(i);
            hit |= k[i] != 0;
            let (x, y) = ((i % w) as i64, (i / w) as i64);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx >= 0 && ny >= 0 && nx < w as i64 && ny < h as i64 {
                        let j = ny as usize * w + nx as usize;
                        if m[j] != 0 && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
        }
        if hit {
            comp.iter().for_each(|&i| out[i] = 1);
        }
    }
    out
}

/// Fill the masked pixels the way the background class needs.
pub fn fill(img: &Rgb, m: &[u8], class: BgClass, pl: &[[f32; 3]; 3], grain: f32) -> Rgb {
    let (w, h) = (img.w, img.h);
    match class {
        BgClass::Flat => {
            let mut o = img.clone();
            for i in 0..w * h {
                if m[i] != 0 {
                    o.px[i] = plane_at(pl, i % w, i / w);
                }
            }
            o
        }
        BgClass::Smooth | BgClass::Structured => push_pull(img, m),
        BgClass::Grain => {
            let mut o = push_pull(img, m);
            let mut rng = Rng(0x9e37_79b9);
            for i in 0..w * h {
                if m[i] != 0 {
                    let n = rng.n() * grain;
                    for c in 0..3 {
                        o.px[i][c] += n;
                    }
                }
            }
            o
        }
    }
}

/// How far the background stays free (no other content) left/right of the box, in px, up to `max`.
/// Only meaningful for Flat backgrounds (uses the plane as the reference).
pub fn free_extent(img: &Rgb, pl: &[[f32; 3]; 3], sigma: f32, inner: Bx, max: usize) -> (usize, usize) {
    let (x0, y0, x1, y1) = inner;
    let thr = (3.0 * sigma).max(10.0);
    let col_free = |x: usize| (y0..y1).all(|y| dist(img.at(x, y), plane_at(pl, x, y)) < thr);
    let mut l = 0;
    while l < max && x0 > l && col_free(x0 - l - 1) {
        l += 1;
    }
    let mut r = 0;
    while r < max && x1 + r < img.w && col_free(x1 + r) {
        r += 1;
    }
    (l, r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 粒のある灰色の地に、白い縦線の「文字」と、線から 2 px の薄い画素（地より 20 明るい: 粒の 3σ より小さく 1.5σ より大きい。縁取りの外側のように、
    /// マスクを 1 px 広げても届かない所）。部品の箱（inner）の中、行の箱の外に青いアイコン
    fn scene() -> (Rgb, Bx, Bx) {
        let (w, h) = (80, 30);
        let mut seed = 12345u32;
        let px = (0..w * h)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let n = ((seed >> 16) % 25) as f32 - 12.0;
                let (x, y) = (i % w, i / w);
                let text = (30..60).contains(&x) && (10..20).contains(&y);
                if text && x % 4 == 0 {
                    [255.0; 3]
                } else if text && x % 4 == 2 {
                    [148.0; 3]
                } else if (8..16).contains(&x) && (11..19).contains(&y) {
                    [215.0, 120.0, 0.0]
                } else {
                    [128.0 + n; 3]
                }
            })
            .collect();
        (Rgb { w, h, px }, (6, 8, 62, 22), (29, 9, 61, 21))
    }

    #[test]
    fn keeps_what_does_not_touch_the_lines_and_takes_the_faint_edge() {
        let (img, inner, line) = scene();
        let halo = |e: &Erased| {
            let all: Vec<usize> = (0..img.w * img.h)
                .filter(|&i| (30..60).contains(&(i % img.w)) && (10..20).contains(&(i / img.w)) && i % img.w % 4 == 2)
                .collect();
            all.iter().filter(|&&i| e.mask[i] != 0).count() as f32 / all.len() as f32
        };
        let icon = |e: &Erased| (11..19).flat_map(|y| (8..16).map(move |x| y * 80 + x)).any(|i| e.mask[i] != 0);
        // 箱だけが手がかりだと、アイコンも消し、薄い縁は粒に紛れて半分も取れない
        let before = erase(&img, inner, 1);
        assert!(icon(&before));
        assert!(halo(&before) < 0.5, "薄い縁: {}", halo(&before));
        // 行の箱を渡すと、アイコンは残し、薄い縁まで消す
        let after = erase_with(&img, inner, 1, Hint::Lines(&[line], 2));
        assert!(!icon(&after));
        assert!(halo(&after) > 0.9, "薄い縁: {}", halo(&after));
    }
}
